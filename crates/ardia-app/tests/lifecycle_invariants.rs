use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ALLOWED_THREAD_SLEEP_FILES: &[(&str, usize)] = &[
    ("crates/ardia-app/src/context_menu_share.rs", 1),
    ("crates/ardia-app/src/control_decide.rs", 1),
    ("crates/ardia-app/src/control_events.rs", 2),
    ("crates/ardia-app/src/control_holds.rs", 1),
    ("crates/ardia-app/src/import_readers/dia_tabs.rs", 2),
    ("crates/ardia-app/src/intro_music.rs", 2),
    ("crates/ardia-app/src/ipc.rs", 1),
    ("crates/ardia-app/src/native_messaging.rs", 1),
    ("crates/ardia-app/src/plugins/official.rs", 1),
    ("crates/ardia-app/src/plugins/service.rs", 5),
    ("crates/ardia-app/src/plugins/service/hooks.rs", 1),
    (
        "crates/ardia-app/src/plugins/service/official_updates.rs",
        1,
    ),
    ("crates/ardia-app/src/plugins/service/program_links.rs", 1),
    ("crates/ardia-app/src/report.rs", 1),
    ("crates/ardia-app/src/scripting.rs", 1),
    ("crates/ardia-app/src/shutdown_watchdog.rs", 1),
    ("crates/ardia-app/src/symbols.rs", 1),
    ("crates/ardia-app/src/sync_engine/mod.rs", 2),
    ("crates/ardia-app/src/webkit/page_safety.rs", 1),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "tests" | "race_lab") {
                continue;
            }
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "tests.rs"
                || name.ends_with("_tests.rs")
                || name == "regressions.rs"
                || name == "guard.rs"
                || name == "import_run_cases.rs"
                || name == "program_control_recovery.rs"
            {
                continue;
            }
            out.push(path);
        }
    }
}

fn skip_literal_or_comment(bytes: &[u8], i: usize) -> Option<usize> {
    let b = bytes[i];
    if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
        let mut j = i + 2;
        let mut nested = 1u32;
        while j + 1 < bytes.len() && nested > 0 {
            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                nested += 1;
                j += 2;
            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                nested -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return Some(j);
    }
    if (b == b'r' || b == b'b') && i + 1 < bytes.len() {
        let mut j = i + 1;
        if b == b'b' && bytes[j] == b'r' {
            j += 1;
        }
        if b == b'r' || j > i + 1 {
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                j += 1;
                while j < bytes.len() {
                    if bytes[j] == b'"' {
                        let mut close = 0usize;
                        while close < hashes
                            && j + 1 + close < bytes.len()
                            && bytes[j + 1 + close] == b'#'
                        {
                            close += 1;
                        }
                        if close == hashes {
                            j += 1 + hashes;
                            return Some(j);
                        }
                    }
                    j += 1;
                }
                return Some(bytes.len());
            }
        }
    }
    if b == b'"' {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
            } else if bytes[j] == b'"' {
                return Some(j + 1);
            } else {
                j += 1;
            }
        }
        return Some(bytes.len());
    }
    if b == b'\'' {
        if i + 2 < bytes.len() && bytes[i + 1] == b'\\' {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j] != b'\'' && j < i + 12 {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\'' {
                return Some(j + 1);
            }
        } else if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
    }
    None
}

fn skip_rust_item(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut bracket_depth = 0i32;
    let mut angle_depth = 0i32;
    let mut saw_brace = false;
    let header_end = bytes[start..]
        .iter()
        .position(|&b| matches!(b, b'{' | b'}' | b';' | b','))
        .map_or(bytes.len(), |p| start + p)
        .min(start + 96);
    let header = std::str::from_utf8(&bytes[start..header_end]).unwrap_or("");
    let is_block_item = header.split_whitespace().take(4).any(|tok| {
        matches!(
            tok,
            "fn" | "mod" | "impl" | "struct" | "enum" | "trait" | "union"
        )
    });
    while i < bytes.len() {
        if let Some(next) = skip_literal_or_comment(bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'{' => {
                brace_depth += 1;
                saw_brace = true;
            }
            b'}' => {
                if !saw_brace
                    && !is_block_item
                    && paren_depth == 0
                    && bracket_depth == 0
                    && angle_depth == 0
                {
                    return i;
                }
                brace_depth -= 1;
                if saw_brace && brace_depth <= 0 {
                    return i + 1;
                }
            }
            b'(' => paren_depth += 1,
            b')' => paren_depth = (paren_depth - 1).max(0),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = (bracket_depth - 1).max(0),
            b'<' if !saw_brace => angle_depth += 1,
            b'>' if !saw_brace && (i == 0 || bytes[i - 1] != b'-') => {
                angle_depth = (angle_depth - 1).max(0);
            }
            b';' if !saw_brace && paren_depth == 0 && bracket_depth == 0 => {
                return i + 1;
            }
            b',' if !saw_brace
                && !is_block_item
                && paren_depth == 0
                && bracket_depth == 0
                && angle_depth == 0 =>
            {
                return i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn split_cfg_args(expr: &str) -> Vec<&str> {
    let bytes = expr.as_bytes();
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut idx = 0;
    while idx < bytes.len() {
        if let Some(next) = skip_literal_or_comment(bytes, idx) {
            idx = next;
            continue;
        }
        match bytes[idx] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                let part = expr[start..idx].trim();
                if !part.is_empty() {
                    args.push(part);
                }
                start = idx + 1;
            }
            _ => {}
        }
        idx += 1;
    }
    let tail = expr[start..].trim();
    if !tail.is_empty() {
        args.push(tail);
    }
    args
}

fn strip_cfg_call<'a>(expr: &'a str, name: &str) -> Option<&'a str> {
    expr.strip_prefix(name)?
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn cfg_expr_requires_test(expr: &str) -> bool {
    let expr = expr.trim();
    if expr == "test" {
        return true;
    }
    if let Some(inner) = strip_cfg_call(expr, "all") {
        return split_cfg_args(inner)
            .into_iter()
            .any(cfg_expr_requires_test);
    }
    if let Some(inner) = strip_cfg_call(expr, "any") {
        let args = split_cfg_args(inner);
        return !args.is_empty() && args.into_iter().all(cfg_expr_requires_test);
    }
    false
}

fn cfg_test_attr_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'#') {
        return None;
    }
    let mut scan = start + 1;
    while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
        scan += 1;
    }
    if bytes.get(scan) != Some(&b'[') {
        return None;
    }
    let mut i = scan;
    let mut bracket = 0i32;
    while i < bytes.len() {
        if let Some(next) = skip_literal_or_comment(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'[' {
            bracket += 1;
        } else if bytes[i] == b']' {
            bracket -= 1;
            if bracket <= 0 {
                let end = i + 1;
                let inside = std::str::from_utf8(&bytes[scan + 1..i]).ok()?.trim();
                let after_cfg = inside.strip_prefix("cfg")?.trim_start();
                let inner = after_cfg.strip_prefix('(')?.strip_suffix(')')?;
                return cfg_expr_requires_test(inner).then_some(end);
            }
        }
        i += 1;
    }
    None
}

fn strip_cfg_test_items(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_literal_or_comment(bytes, i) {
            for &b in &bytes[i..next] {
                out.push(if b == b'\n' { '\n' } else { ' ' });
            }
            i = next;
            continue;
        }
        if let Some(attr_end) = cfg_test_attr_end(bytes, i) {
            let line_start = bytes[..i]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |p| p + 1);
            let only_ws_before = bytes[line_start..i]
                .iter()
                .all(|&b| b == b' ' || b == b'\t');
            if only_ws_before {
                let mut after = attr_end;
                loop {
                    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    if after + 1 < bytes.len()
                        && bytes[after] == b'/'
                        && (bytes[after + 1] == b'/' || bytes[after + 1] == b'*')
                        && let Some(next) = skip_literal_or_comment(bytes, after)
                    {
                        after = next;
                        continue;
                    }
                    if after + 1 < bytes.len() && bytes[after] == b'#' && bytes[after + 1] == b'[' {
                        let mut bracket = 0i32;
                        while after < bytes.len() {
                            if let Some(next) = skip_literal_or_comment(bytes, after) {
                                after = next;
                                continue;
                            }
                            if bytes[after] == b'[' {
                                bracket += 1;
                            } else if bytes[after] == b']' {
                                bracket -= 1;
                                if bracket <= 0 {
                                    after += 1;
                                    break;
                                }
                            }
                            after += 1;
                        }
                        continue;
                    }
                    break;
                }
                i = skip_rust_item(bytes, after);
                continue;
            }
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn count_bare_call(code: &str, ident: &str) -> usize {
    let bytes = code.as_bytes();
    let needle = ident.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if bytes[i..].starts_with(needle) {
            let prev_ok = i == 0 || {
                let p = bytes[i - 1];
                !(p.is_ascii_alphanumeric() || p == b'_' || p == b':' || p == b'.')
            };
            let mut after = i + needle.len();
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
            if prev_ok && after < bytes.len() && bytes[after] == b'(' {
                count += 1;
                i = after + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

fn count_qualified_call(code: &str, path: &str) -> usize {
    let bytes = code.as_bytes();
    let needle = path.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if bytes[i..].starts_with(needle) {
            let mut after = i + needle.len();
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
            if after < bytes.len() && bytes[after] == b'(' {
                count += 1;
                i = after + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

fn find_use_tree(stmt: &str) -> Option<&str> {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if &bytes[i..i + 3] == b"use" {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_ok = bytes[i + 3].is_ascii_whitespace() || bytes[i + 3] == b'{';
            if prev_ok && next_ok {
                return Some(stmt[i + 3..].trim());
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (idx, ch) in text.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                let part = text[start..idx].trim();
                if !part.is_empty() {
                    parts.push(part);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn walk_use_tree<'a>(
    tree: &'a str,
    prefix: &[&'a str],
    thread_modules: &mut BTreeSet<String>,
    spawn_names: &mut BTreeSet<String>,
    builder_names: &mut BTreeSet<String>,
    sleep_names: &mut BTreeSet<String>,
) {
    let tree = tree.trim();
    if tree.is_empty() {
        return;
    }
    if let Some(open) = tree.find('{')
        && let Some(close) = tree.rfind('}')
        && close > open
    {
        let head = tree[..open].trim().trim_end_matches("::").trim();
        let mut next_prefix: Vec<&str> = prefix.to_vec();
        for seg in head.split("::") {
            let seg = seg.trim();
            if !seg.is_empty() {
                next_prefix.push(seg);
            }
        }
        for branch in split_top_level_commas(&tree[open + 1..close]) {
            walk_use_tree(
                branch,
                &next_prefix,
                thread_modules,
                spawn_names,
                builder_names,
                sleep_names,
            );
        }
        return;
    }
    let words: Vec<&str> = tree.split_whitespace().collect();
    let (path_owned, alias) = if words.len() >= 3 && words[words.len() - 2] == "as" {
        (
            words[..words.len() - 2].concat(),
            Some(words[words.len() - 1]),
        )
    } else {
        (words.concat(), None)
    };
    if alias == Some("_") {
        return;
    }
    let mut full: Vec<&str> = prefix.to_vec();
    for seg in path_owned.split("::") {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        if seg == "self" && !full.is_empty() {
            continue;
        }
        full.push(seg);
    }
    match full.as_slice() {
        ["std", "thread"] => {
            if let Some(name) = alias {
                thread_modules.insert(name.to_owned());
            }
        }
        ["std", "thread", "spawn"] => {
            spawn_names.insert(alias.unwrap_or("spawn").to_owned());
        }
        ["std", "thread", "Builder"] => {
            builder_names.insert(alias.unwrap_or("Builder").to_owned());
        }
        ["std", "thread", "sleep"] => {
            sleep_names.insert(alias.unwrap_or("sleep").to_owned());
        }
        ["std", "thread", "*"] => {
            spawn_names.insert("spawn".to_owned());
            builder_names.insert("Builder".to_owned());
            sleep_names.insert("sleep".to_owned());
        }
        _ => {}
    }
}

fn analyze_thread_sleep_usage(source: &str) -> (bool, usize) {
    let prod = strip_cfg_test_items(source);
    let mut thread_modules = BTreeSet::from(["thread".to_owned()]);
    let mut spawn_names = BTreeSet::new();
    let mut builder_names = BTreeSet::new();
    let mut sleep_names = BTreeSet::new();
    for stmt in prod.split(';') {
        if let Some(tree) = find_use_tree(stmt) {
            walk_use_tree(
                tree,
                &[],
                &mut thread_modules,
                &mut spawn_names,
                &mut builder_names,
                &mut sleep_names,
            );
        }
    }
    let spawns_thread = thread_modules.iter().any(|m| {
        count_qualified_call(&prod, &format!("{m}::spawn")) > 0
            || prod.contains(&format!("{m}::Builder"))
    }) || spawn_names
        .iter()
        .any(|name| count_bare_call(&prod, name) > 0)
        || builder_names
            .iter()
            .any(|name| prod.contains(&format!("{name}::new")));
    let mut sleep_count = 0usize;
    for m in &thread_modules {
        sleep_count += count_qualified_call(&prod, &format!("{m}::sleep"));
    }
    for name in &sleep_names {
        sleep_count += count_bare_call(&prod, name);
    }
    (spawns_thread, sleep_count)
}

#[test]
fn no_unapproved_thread_spawn_plus_sleep_timers_outside_timer_wheel() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_files(&root.join("crates/ardia-app/src"), &mut files);
    collect_rs_files(&root.join("crates/ardia-ui/src"), &mut files);
    files.sort();

    let allowed: BTreeMap<&str, usize> = ALLOWED_THREAD_SLEEP_FILES.iter().copied().collect();
    let mut found: BTreeMap<String, usize> = BTreeMap::new();

    for path in files {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&path).expect("read rs file");
        let (spawns_thread, sleep_count) = analyze_thread_sleep_usage(&text);
        if spawns_thread && sleep_count > 0 {
            found.insert(rel, sleep_count);
        }
    }

    let unexpected: Vec<(&String, &usize)> = found
        .iter()
        .filter(|(path, count)| allowed.get(path.as_str()).is_none_or(|max| *count > max))
        .collect();
    assert!(
        unexpected.is_empty(),
        "new or increased thread::spawn + thread::sleep pattern(s) found outside TimerWheel (use counted::schedule_under or counted::sleep_under): {unexpected:?}"
    );

    let stale: Vec<(&&str, &usize)> = allowed
        .iter()
        .filter(|(path, expected)| found.get(**path) != Some(*expected))
        .collect();
    assert!(
        stale.is_empty(),
        "update ALLOWED_THREAD_SLEEP_FILES counts to match production code: stale={stale:?}, found={found:?}"
    );
}

#[test]
fn timer_guard_handles_quoted_cfg_test_markers_and_imported_sleep_spawn() {
    let quoted_marker = concat!(
        "const DOC: &str = r#\"\n#[cfg(test)]\n\"#;\n",
        "fn prod() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(quoted_marker), (true, 1));

    let after_trailing_test_field = concat!(
        "struct S {\n    #[cfg(test)]\n    flag: bool\n}\n",
        "use std::{thread::{sleep, spawn}, time::Duration};\n",
        "fn prod() { spawn(|| sleep(Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(after_trailing_test_field),
        (true, 1)
    );

    let separate_branches_use = concat!(
        "use std::{thread::sleep, thread::spawn};\n",
        "fn prod() { spawn(|| sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(separate_branches_use), (true, 1));

    let renamed_grouped_use = concat!(
        "use std::{thread::sleep as pause, thread::spawn as start};\n",
        "fn prod() { start(|| pause(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(renamed_grouped_use), (true, 1));

    let outer_grouped_use = concat!(
        "use {crate::Settings, std::thread::{sleep as pause, spawn as start}};\n",
        "fn prod() { start(|| pause(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(outer_grouped_use), (true, 1));

    let sibling_local_thread_use = concat!(
        "use {std::time::Duration, crate::thread::{sleep as pause, spawn as start}};\n",
        "fn prod() { start(|| pause(Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(sibling_local_thread_use),
        (false, 0)
    );

    let local_self_std_use = concat!(
        "use self::std::thread::{sleep as pause, spawn as start};\n",
        "fn prod() { start(|| pause(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(local_self_std_use), (false, 0));

    let multiline_as_use = concat!(
        "use std::thread::{spawn as\nstart, sleep as pause};\n",
        "fn prod() { start(|| pause(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(multiline_as_use), (true, 1));

    let grouped_self_module_alias = concat!(
        "use std::thread::{self as worker};\n",
        "fn prod() { worker::spawn(|| worker::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(grouped_self_module_alias),
        (true, 1)
    );

    let doc_bracket_attr_on_test = concat!(
        "#[cfg(test)]\n#[doc = r#\"[\"#]\nfn helper() {}\n",
        "fn prod() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(doc_bracket_attr_on_test),
        (true, 1)
    );

    let comment_between_test_attrs = concat!(
        "#[cfg(test)]\n",
        "/",
        "/ note\n",
        "#[doc = stringify!({ example })]\n",
        "fn helper() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(comment_between_test_attrs),
        (false, 0)
    );

    let prod_any_cfg = concat!(
        "#[cfg(all(unix, any(test, target_os = \"macos\")))]\n",
        "fn prod() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(prod_any_cfg), (true, 1));

    let quoted_comma_cfg = concat!(
        "#[cfg(all(unix, review_mode = \"a,test,b\"))]\n",
        "fn prod() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(quoted_comma_cfg), (true, 1));

    let raw_string_cfg = concat!(
        "#[cfg(all(unix, review_mode = r#\"a\",test,\"b\"#))]\n",
        "fn prod() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(raw_string_cfg), (true, 1));

    let single_use_not_counted = concat!(
        "use std::thread::sleep;\n",
        "fn prod() { std::thread::spawn(|| sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(
        analyze_thread_sleep_usage(single_use_not_counted),
        (true, 1)
    );

    let spaced_cfg_test = concat!(
        "#[cfg (test)]\n",
        "fn helper() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
    );
    assert_eq!(analyze_thread_sleep_usage(spaced_cfg_test), (false, 0));

    let only_in_test = concat!(
        "#[cfg(all(test, target_os = \"macos\"))]\nmod tests {\n",
        "    fn t() { std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(1))); }\n",
        "}\n",
    );
    assert_eq!(analyze_thread_sleep_usage(only_in_test), (false, 0));
}

#[test]
fn shared_timer_wheel_wakes_translate_sleep_within_independent_deadline() {
    use std::sync::mpsc;

    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let result =
            futures::executor::block_on(ardia_app::translate::sleep(Duration::from_millis(15)))
                .map_err(|_| "translate::sleep canceled");
        let _ = tx.send(result);
    });

    let outcome = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("translate::sleep must wake within independent 5s deadline");
    waiter.join().expect("waiter thread joins");
    assert_eq!(outcome, Ok(()), "translate::sleep must resolve Ok(())");
}
