use std::path::Path;

use ardia_ui::plugins::model::{ConsentOwner, PluginHost};
use parking_lot::Mutex;

use super::*;

#[derive(Default)]
struct FakeEnv {
    notified: Mutex<usize>,
    opened: Mutex<Vec<(WindowId, String)>>,
    opened_after: Mutex<Vec<(WindowId, String, Option<TabId>)>>,
    toasts: Mutex<Vec<String>>,
    urls: Mutex<HashMap<TabId, String>>,
    browser: Mutex<Option<Arc<ardia_state::BrowserState>>>,
    page_text: Mutex<Option<Value>>,
    navigate_while_reading: Mutex<Option<String>>,
    documents: Mutex<HashMap<TabId, i32>>,
    commit_while_reading: Mutex<Option<i32>>,
    engine_thread: Mutex<Option<std::thread::ThreadId>>,
    evaluations: Mutex<usize>,
    on_document_reads: Mutex<std::collections::VecDeque<DocumentReadHook>>,
}

type DocumentReadHook = Option<Box<dyn FnOnce() + Send>>;

thread_local! {
    static RUNNING_ON_MAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl FakeEnv {
    fn navigate(&self, url: &str) {
        let mut browser = self.browser.lock();
        let Some(current) = browser.as_ref() else {
            return;
        };
        let mut next = (**current).clone();
        for tab in Arc::make_mut(&mut next.tabs).values_mut() {
            Arc::make_mut(tab).url = url.to_owned();
        }
        *browser = Some(Arc::new(next));
    }
}

impl PluginEnv for FakeEnv {
    fn notify(&self) {
        *self.notified.lock() += 1;
    }
    fn window_eligible(&self, window: &WindowId) -> bool {
        window.as_str() != "private"
    }
    fn focused_window(&self) -> Option<WindowId> {
        Some(WindowId::new("w1"))
    }
    fn open_url(&self, window: &WindowId, url: &str, _: bool) -> Option<TabId> {
        self.opened.lock().push((window.clone(), url.to_owned()));
        Some(TabId::new("new-tab"))
    }
    fn open_url_after(
        &self,
        window: &WindowId,
        url: &str,
        activate: bool,
        after: Option<&TabId>,
    ) -> Option<TabId> {
        let mut opened_after = self.opened_after.lock();
        let id = TabId::new(format!("new-tab-{}", opened_after.len() + 1));
        opened_after.push((window.clone(), url.to_owned(), after.cloned()));
        drop(opened_after);
        let _ = self.open_url(window, url, activate);
        Some(id)
    }
    fn toast(&self, _: &WindowId, title: &str, _: Option<&str>) {
        self.toasts.lock().push(title.to_owned());
    }
    fn host_action(&self, _: HostAction, _: &WindowId, _: &TabId) {}
    fn tab_url(&self, tab: &TabId) -> Option<String> {
        self.urls.lock().get(tab).cloned()
    }
    fn tab_window(&self, _: &TabId) -> Option<WindowId> {
        Some(WindowId::new("w1"))
    }
    fn app_version(&self) -> String {
        "9.9.9".into()
    }
    fn control_on(&self) -> bool {
        false
    }
    fn open_plugin_settings(&self, _: &str) {}
    fn confirm(
        &self,
        _: &WindowId,
        _: String,
        _: String,
        _: String,
        _: bool,
        answer: Box<dyn FnOnce(Option<bool>) + Send>,
    ) {
        answer(Some(true));
    }
    fn state(&self) -> Option<Arc<ardia_state::BrowserState>> {
        self.browser.lock().clone()
    }
    fn dispatch(&self, _: ardia_state::Action) -> Result<Option<TabId>, String> {
        Ok(None)
    }
    fn watch_state(&self, _: Box<dyn Fn(Arc<ardia_state::BrowserState>) + Send + Sync>) {}
    fn control(&self, method: &str, _: Value, done: ControlDone) {
        done(Ok(json!({ "ran": method })));
    }
    fn evaluate(&self, tab: &TabId, _: &str, done: Box<dyn FnOnce(Option<Value>) + Send>) {
        *self.evaluations.lock() += 1;
        if let Some(url) = self.navigate_while_reading.lock().take() {
            self.navigate(&url);
        }
        if let Some(document) = self.commit_while_reading.lock().take() {
            self.documents.lock().insert(tab.clone(), document);
        }
        done(self.page_text.lock().clone());
    }
    fn document_of(&self, tab: &TabId) -> Option<i32> {
        let hook = self.on_document_reads.lock().pop_front().flatten();
        if let Some(hook) = hook {
            hook();
        }
        let engine_thread = *self.engine_thread.lock();
        let reachable = RUNNING_ON_MAIN.get()
            || engine_thread.is_none_or(|main| main == std::thread::current().id());
        reachable
            .then(|| self.documents.lock().get(tab).copied())
            .flatten()
    }
    fn on_main(&self, job: Box<dyn FnOnce() + Send>) {
        let was = RUNNING_ON_MAIN.replace(true);
        job();
        RUNNING_ON_MAIN.set(was);
    }
}

fn write_plugin(root: &Path, name: &str, manifest: &str, files: &[(&str, &str)]) {
    let folder = root.join("config/plugins").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("plugin.json"), manifest).unwrap();
    for (file, text) in files {
        let path = folder.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn service(root: &Path) -> (Arc<PluginService>, Arc<FakeEnv>) {
    let env = Arc::new(FakeEnv::default());
    let data = std::fs::canonicalize(root).unwrap();
    let folders = PluginFolders {
        data_dir: data.clone(),
        config_dir: data.join("config"),
        pin: Vec::new(),
    };
    (PluginService::new(folders, env.clone()), env)
}

fn approve(service: &PluginService, name: &str) {
    assert!(service.request_consent(name, ConsentOwner::Settings));
    let request = PluginHost::consent(service).unwrap();
    assert!(service.answer_consent(ConsentOwner::Settings, request.id, true));
}

const DEV: &str = r#"{"manifest":2,"name":"dev","title":"Dev","icon":"hammer",
"sidecar":{"run":["/bin/sh","helper.sh"]},
"contributes":{"siteSwitches":[{"key":"on","title":"Dev Mode","icon":"hammer"}],
 "pageBar":{"look":"stripes","when":{"siteSwitch":"on"},"buttons":["siteControls","address","console"]},
 "commands":[{"name":"go","title":"Go","tool":"go"}],"tools":[{"name":"go","title":"Go"}],
 "toolbar":[{"id":"run","title":"Run","icon":"play","command":"go"}]}}"#;

const HELPER: &str = r#"echo '{"id":1,"method":"hello"}' >&3
echo '{"id":2,"method":"ui.showQuickPick","params":{"items":[{"id":"a","title":"Alpha"},{"id":"b","title":"Beta"}],"options":{"title":"Pick"}}}' >&3
echo '{"id":3,"method":"toolbar.update","params":{"itemId":"run","update":{"label":"Busy","badge":3}}}' >&3
while read -r line <&3; do
  echo "$line" >> "$HOME/got.txt"
done
"#;

fn wait_for(what: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !what() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn consent_enables_a_sidecar_that_drives_quick_picks_and_toolbar_state() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(dir.path(), "dev", DEV, &[("helper.sh", HELPER)]);
    let (service, env) = service(dir.path());
    service.start();
    assert!(PluginHost::toolbar_items(service.as_ref()).is_empty());
    assert!(service.request_consent("dev", ConsentOwner::Settings));
    let request = PluginHost::consent(service.as_ref()).unwrap();
    assert_eq!(request.verb, ConsentVerb::TurnOn);
    assert!(
        request
            .lines
            .iter()
            .any(|l| l.text == "Runs a program in the background: /bin/sh helper.sh")
    );
    assert!(!service.answer_consent(ConsentOwner::Window, request.id, true));
    assert!(service.answer_consent(ConsentOwner::Settings, request.id, true));
    let saved = read_records(&service.folders().data_dir);
    assert!(saved["dev"].enabled);
    wait_for(|| PluginHost::quick_pick(service.as_ref()).is_some());
    let pick = PluginHost::quick_pick(service.as_ref()).unwrap();
    assert_eq!(pick.options.title.as_deref(), Some("Pick"));
    assert_eq!(pick.plugin_title.as_deref(), Some("Dev"));
    wait_for(|| {
        PluginHost::toolbar_items(service.as_ref())
            .first()
            .is_some_and(|i| i.state.label.is_some())
    });
    let items = PluginHost::toolbar_items(service.as_ref());
    assert_eq!(items[0].state.label, Some(Some("Busy".into())));
    service.resolve_quick_pick(pick.id, Some(vec!["b".into(), "zzz".into()]));
    let got = service
        .folders()
        .data_dir
        .join("PluginData/dev/home/got.txt");
    wait_for(|| std::fs::read_to_string(&got).is_ok_and(|t| t.contains("\"picked\"")));
    let text = std::fs::read_to_string(&got).unwrap();
    assert!(
        text.contains(r#"{"id":1,"result":{"app":"Ardia""#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"id":2,"result":{"picked":["b"]}}"#),
        "{text}"
    );
    assert!(*env.notified.lock() > 0);
    service.stop_all();
}

#[test]
fn site_switches_drive_page_bars_and_are_saved() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "dev",
        DEV,
        &[("helper.sh", "while read -r l <&3; do :; done\n")],
    );
    let (service, env) = service(dir.path());
    service.start();
    approve(&service, "dev");
    let tab = TabId::new("t1");
    env.urls
        .lock()
        .insert(tab.clone(), "http://localhost:3000/app".into());
    let rows = PluginHost::site_switch_rows(service.as_ref(), &tab);
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].on);
    assert!(PluginHost::page_bar(service.as_ref(), &WindowId::new("w1"), &tab).is_none());
    PluginHost::set_site_switch(
        service.as_ref(),
        "dev",
        "on",
        "http://localhost:3000/app",
        true,
    );
    assert!(PluginHost::site_switch_rows(service.as_ref(), &tab)[0].on);
    let bar = PluginHost::page_bar(service.as_ref(), &WindowId::new("w1"), &tab).unwrap();
    assert_eq!(bar.buttons.len(), 3);
    assert!(PluginHost::page_bar(service.as_ref(), &WindowId::new("private"), &tab).is_none());
    let saved = read_records(&service.folders().data_dir);
    assert!(saved["dev"].site_switch("on", "http://localhost:3000"));
    service.stop_all();
}

#[test]
fn surfaces_mount_when_a_main_plugin_is_ready_and_render_its_trees() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "views",
        r#"{"manifest":2,"name":"views","title":"Views","sidecar":{"run":["/bin/sh","helper.sh"]},
        "contributes":{"panels":[{"id":"side","title":"Side","mode":"sidecar","file":"page/index.html"}]}}"#,
        &[
            (
                "helper.sh",
                "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
            ),
            ("page/index.html", "<p>hi</p>"),
        ],
    );
    let (service, env) = service(dir.path());
    service.start();
    approve(&service, "views");
    let window = WindowId::new("w1");
    assert!(service.open_panel(&window, "views", "side").is_ok());
    let side = PluginHost::side_panel(service.as_ref(), &window);
    let card = side.shown.unwrap();
    assert_eq!(card.title, "Side");
    assert_eq!(
        card.content,
        PanelContent::File("ardia-plugin://views/page/index.html".into())
    );
    PluginHost::close_side_panel(service.as_ref(), &window, "views");
    assert!(
        PluginHost::side_panel(service.as_ref(), &window)
            .shown
            .is_none()
    );
    assert!(
        service
            .open_panel(&WindowId::new("private"), "views", "side")
            .is_err()
    );
    wait_for(|| {
        matches!(
            service.process_state("views"),
            Some(ProcessState::Running { .. })
        )
    });
    PluginHost::mount_surface(
        service.as_ref(),
        SurfaceMount {
            plugin: "views".into(),
            instance: "list#1".into(),
            view: "list".into(),
            kind: SurfaceKind::Sidebar,
            window: window.clone(),
            context: Map::new(),
        },
    );
    let got = service
        .folders()
        .data_dir
        .join("PluginData/views/home/got.txt");
    wait_for(|| std::fs::read_to_string(&got).is_ok_and(|t| t.contains("\"surface\":\"mount\"")));
    assert!(PluginHost::fire(
        service.as_ref(),
        "views",
        "list#1",
        &window,
        "h1",
        vec![json!(1)],
        true
    ));
    wait_for(|| std::fs::read_to_string(&got).is_ok_and(|t| t.contains("\"handlerId\":\"h1\"")));
    let run = match service.process_state("views") {
        Some(ProcessState::Running { run }) => run,
        other => panic!("{other:?}"),
    };
    service.handle_line(
        "views",
        run,
        r#"{"id":5,"method":"surface.render","params":{"surfaceId":"list#1","tree":{"type":"List","children":[]}}}"#,
    );
    assert_eq!(
        PluginHost::surface_tree(service.as_ref(), "views", "list#1")
            .unwrap()
            .kind,
        "List"
    );
    let _ = env;
    service.stop_all();
}

#[test]
fn storage_and_toasts_follow_permissions_and_limits() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "keep",
        r#"{"manifest":2,"name":"keep","title":"Keep","permissions":{"storage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (service, env) = service(dir.path());
    service.start();
    approve(&service, "keep");
    wait_for(|| {
        matches!(
            service.process_state("keep"),
            Some(ProcessState::Running { .. })
        )
    });
    let Some(ProcessState::Running { run }) = service.process_state("keep") else {
        unreachable!()
    };
    service.handle_line(
        "keep",
        run,
        r#"{"id":1,"method":"storage.set","params":{"key":"k","value":{"n":1}}}"#,
    );
    service.handle_line(
        "keep",
        run,
        r#"{"id":2,"method":"storage.get","params":{"key":"k"}}"#,
    );
    service.handle_line(
        "keep",
        run,
        r#"{"id":3,"method":"ui.showToast","params":{"title":"Saved"}}"#,
    );
    service.handle_line(
        "keep",
        run,
        r#"{"id":4,"method":"ui.showToast","params":{"title":"Again"}}"#,
    );
    service.handle_line("keep", run, r#"{"id":5,"method":"nope"}"#);
    service.handle_line("keep", run, "not json");
    let got = service
        .folders()
        .data_dir
        .join("PluginData/keep/home/got.txt");
    wait_for(|| std::fs::read_to_string(&got).is_ok_and(|t| t.lines().count() >= 6));
    let text = std::fs::read_to_string(&got).unwrap();
    assert!(
        text.contains(r#"{"id":2,"result":{"found":true,"value":{"n":1}}}"#),
        "{text}"
    );
    assert!(text.contains("at most every 1.5 s"), "{text}");
    assert!(text.contains("unknown_method"), "{text}");
    assert!(text.contains("The line isn't JSON."), "{text}");
    assert_eq!(*env.toasts.lock(), vec!["Saved".to_owned()]);
    let stored = std::fs::read_to_string(
        service
            .folders()
            .data_dir
            .join("PluginData/keep/storage.json"),
    )
    .unwrap();
    assert_eq!(stored, r#"{"k":{"n":1}}"#);
    service.stop_all();
}

#[test]
fn storage_never_follows_links_or_reads_past_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "keep",
        r#"{"manifest":2,"name":"keep","title":"Keep","permissions":{"storage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[("h.sh", "while read -r l <&3; do :; done\n")],
    );
    let (service, _env) = service(dir.path());
    service.start();
    approve(&service, "keep");
    let run = running(&service, "keep");
    let manifest = service.state.lock().active("keep").cloned().unwrap();
    let call = |method: &str, params: Value| {
        service.storage("keep", run, &manifest, method, params.as_object().unwrap())
    };
    let folder = service.folders().data_folder("keep").unwrap();
    let outside = dir.path().join("outside.json");
    std::fs::write(&outside, r#"{"secret":1}"#).unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("storage.json")).unwrap();
    assert!(call("storage.keys", json!({})).get("error").is_some());
    std::fs::remove_file(folder.join("storage.json")).unwrap();
    assert_eq!(call("storage.keys", json!({})), ok(json!([])));
    std::os::unix::fs::symlink(&outside, folder.join("storage.json.saving")).unwrap();
    assert_eq!(
        call("storage.set", json!({ "key": "k", "value": 1 })),
        ok(json!({ "ok": true }))
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        r#"{"secret":1}"#
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("storage.json")).unwrap(),
        r#"{"k":1}"#
    );
    std::fs::remove_file(folder.join("storage.json")).unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("storage.json")).unwrap();
    assert!(
        call("storage.set", json!({ "key": "k", "value": 2 }))
            .get("error")
            .is_some()
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        r#"{"secret":1}"#
    );
    std::fs::remove_file(folder.join("storage.json")).unwrap();
    service.state.lock().storage.clear();
    std::fs::write(
        folder.join("storage.json"),
        format!(r#"{{"k":"{}"}}"#, "x".repeat(MAX_STORAGE_BYTES)),
    )
    .unwrap();
    assert!(call("storage.keys", json!({})).get("error").is_some());
    let leftovers: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with(".storage.json."))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn removing_a_linked_plugin_removes_the_link_its_secrets_and_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _env) = service(dir.path());
    let real = service.folders().data_dir.join("elsewhere/linked");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(
        real.join("plugin.json"),
        r#"{"manifest":2,"name":"linked","title":"Linked"}"#,
    )
    .unwrap();
    let root = service.folders().user_root();
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(&real, root.join("linked")).unwrap();
    service.set_isolated(true);
    service.start();
    approve(&service, "linked");
    service.secrets.set("linked", "token", "abc").unwrap();
    assert!(service.remove_plugin("linked"));
    assert!(real.join("plugin.json").is_file());
    assert!(std::fs::symlink_metadata(root.join("linked")).is_err());
    assert_eq!(service.secrets.get("linked", "token").unwrap(), None);
    assert!(service.secrets.keys("linked").unwrap().is_empty());
    assert!(!read_records(&service.folders().data_dir).contains_key("linked"));
    std::os::unix::fs::symlink(&real, root.join("linked")).unwrap();
    service.rescan();
    assert!(service.request_consent("linked", ConsentOwner::Settings));
    assert_eq!(service.secrets.get("linked", "token").unwrap(), None);
}

#[test]
fn a_folder_swapped_in_during_removal_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "swap",
        r#"{"manifest":2,"name":"swap","title":"Swap"}"#,
        &[],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "swap");
    let entry = service.folders().user_root().join("swap");
    std::fs::remove_dir_all(&entry).unwrap();
    write_plugin(
        dir.path(),
        "swap",
        r#"{"manifest":2,"name":"swap","title":"Other"}"#,
        &[],
    );
    assert!(!service.remove_plugin("swap"));
    assert!(entry.join("plugin.json").is_file());
}

fn running(service: &PluginService, name: &str) -> u64 {
    wait_for(|| {
        matches!(
            service.process_state(name),
            Some(ProcessState::Running { .. })
        )
    });
    match service.process_state(name) {
        Some(ProcessState::Running { run }) => run,
        _ => unreachable!(),
    }
}

#[test]
fn a_removal_confirmed_for_one_folder_never_removes_its_replacement() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "swap",
        r#"{"manifest":2,"name":"swap","title":"Swap"}"#,
        &[],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "swap");
    let confirmed = service.removal_identity("swap").unwrap();
    let entry = service.folders().user_root().join("swap");
    std::fs::remove_dir_all(&entry).unwrap();
    write_plugin(
        dir.path(),
        "swap",
        r#"{"manifest":2,"name":"swap","title":"Other"}"#,
        &[],
    );
    service.rescan();
    let removal = service.remove_confirmed("swap", &confirmed);
    assert!(!removal.removed);
    assert_eq!(
        removal.reason.as_deref(),
        Some("It changed while you were deciding. Try again.")
    );
    assert!(entry.join("plugin.json").is_file());
}

#[test]
fn an_entry_whose_folder_cant_be_read_is_never_removed() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "gone",
        r#"{"manifest":2,"name":"gone","title":"Gone"}"#,
        &[],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "gone");
    let confirmed = service.removal_identity("gone").unwrap();
    let entry = service.folders().user_root().join("gone");
    std::fs::remove_dir_all(&entry).unwrap();
    std::os::unix::fs::symlink(dir.path().join("nowhere"), &entry).unwrap();
    let removal = service.remove_confirmed("gone", &confirmed);
    assert!(!removal.removed, "{removal:?}");
    assert!(std::fs::symlink_metadata(&entry).is_ok());
}

#[test]
fn a_removal_that_cant_forget_its_record_says_so() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "stuck",
        r#"{"manifest":2,"name":"stuck","title":"Stuck"}"#,
        &[],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "stuck");
    assert!(service.turn_plugin_off("stuck"));
    let confirmed = service.removal_identity("stuck").unwrap();
    let blocker = service.folders().data_dir.join("plugins.json.saving");
    std::fs::create_dir(&blocker).unwrap();
    let removal = service.remove_confirmed("stuck", &confirmed);
    std::fs::remove_dir(&blocker).unwrap();
    assert!(removal.removed, "{removal:?}");
    assert!(
        removal
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("plugins.json couldn't be updated")),
        "{removal:?}"
    );
    assert!(!service.state.lock().records.contains_key("stuck"));
}

#[test]
fn a_secret_write_that_arrives_after_removal_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = r#"{"manifest":2,"name":"vault","title":"Vault","permissions":{"secrets":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#;
    let helper = [("h.sh", "while read -r l <&3; do :; done\n")];
    write_plugin(dir.path(), "vault", manifest, &helper);
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "vault");
    let run = running(&service, "vault");
    let m = service.state.lock().active("vault").cloned().unwrap();
    assert!(service.remove_plugin("vault"));
    let params = json!({ "key": "token", "value": "late" });
    let answer = service.answer(
        "vault",
        run,
        &m,
        &json!(9),
        "secrets.set",
        params.as_object().unwrap(),
    );
    assert_eq!(
        answer.as_ref().map(|a| a["error"]["code"].clone()),
        Some(json!("refused")),
        "{answer:?}"
    );
    assert_eq!(service.secrets.get("vault", "token").unwrap(), None);
    assert!(service.secrets.keys("vault").unwrap().is_empty());
    service.stop_all();
}

#[test]
fn a_removal_stops_when_turning_the_plugin_off_cant_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "held",
        r#"{"manifest":2,"name":"held","title":"Held"}"#,
        &[],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "held");
    assert!(service.state.lock().records["held"].enabled);
    let confirmed = service.removal_identity("held").unwrap();
    let blocker = service.folders().data_dir.join("plugins.json.saving");
    std::fs::create_dir(&blocker).unwrap();
    let removal = service.remove_confirmed("held", &confirmed);
    std::fs::remove_dir(&blocker).unwrap();
    assert!(!removal.removed, "{removal:?}");
    assert_eq!(
        removal.reason.as_deref(),
        Some("It couldn't be turned off, because plugins.json couldn't be saved.")
    );
    assert!(
        service
            .folders()
            .user_root()
            .join("held/plugin.json")
            .is_file()
    );
    assert!(read_records(&service.folders().data_dir)["held"].enabled);
}

#[test]
fn data_left_by_a_removal_is_deleted_on_the_next_rescan() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let manifest = r#"{"manifest":2,"name":"messy","title":"Messy"}"#;
    write_plugin(dir.path(), "messy", manifest, &[]);
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "messy");
    service.secrets.set("messy", "token", "abc").unwrap();
    let data = service.folders().data_dir.join("PluginData/messy");
    let locked = data.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("kept.txt"), "old").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let confirmed = service.removal_identity("messy").unwrap();
    let removal = service.remove_confirmed("messy", &confirmed);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(removal.removed, "{removal:?}");
    assert!(
        removal
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("its data couldn't be deleted")),
        "{removal:?}"
    );
    assert!(!service.folders().user_root().join("messy").exists());
    assert_eq!(service.secrets.get("messy", "token").unwrap(), None);
    assert!(!read_records(&service.folders().data_dir).contains_key("messy"));
    assert!(locked.join("kept.txt").is_file());
    write_plugin(dir.path(), "messy", manifest, &[]);
    service.rescan();
    assert!(std::fs::symlink_metadata(&data).is_err());
    assert!(service.removal_identity("messy").is_some());
}

#[test]
fn a_fetch_that_times_out_after_sharing_restarts_is_not_counted_in_the_new_period() {
    let started = crate::telemetry::test_client::start_shared(true);
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "slow",
        r#"{"manifest":2,"name":"slow","title":"Slow","permissions":{"network":"*"},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "slow");
    let run = running(&service, "slow");
    let got = service
        .folders()
        .data_dir
        .join("PluginData/slow/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let holding = Arc::new(Mutex::new(Vec::new()));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            holding.lock().push(stream);
        }
    });
    let mut manifest = service.state.lock().active("slow").cloned().unwrap();
    manifest.permissions.network = Network::Hosts(vec!["127.0.0.1".into()]);
    let fetch = |id: i64| {
        let params = json!({ "url": format!("http://127.0.0.1:{port}/"), "timeoutMs": 1000 });
        service.net_fetch(
            "slow",
            run,
            &manifest,
            &json!(id),
            params.as_object().unwrap(),
        )
    };
    let timeouts = |consent: Option<&ardia_telemetry::Consent>| {
        ardia_telemetry::counts::take(consent)
            .get("plugin_net_fetch_timeouts")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    assert!(fetch(1).is_none());
    started
        .client
        .set_sharing(false, ardia_telemetry::SharingSource::Settings, None);
    started
        .client
        .set_sharing(true, ardia_telemetry::SharingSource::Settings, None);
    let next = ardia_telemetry::consent_now();
    timeouts(next.as_ref());
    wait_for(|| lines().contains(r#""id":1"#));
    assert!(lines().contains("it timed out"), "{}", lines());
    assert_eq!(timeouts(next.as_ref()), 0);
    assert!(fetch(2).is_none());
    wait_for(|| lines().contains(r#""id":2"#));
    assert_eq!(timeouts(next.as_ref()), 1);
    service.stop_all();
}

#[test]
fn a_plugin_installed_under_a_removed_name_starts_with_empty_storage() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = r#"{"manifest":2,"name":"keep","title":"Keep","permissions":{"storage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#;
    let helper = [("h.sh", "while read -r l <&3; do :; done\n")];
    write_plugin(dir.path(), "keep", manifest, &helper);
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "keep");
    let call = |method: &str, params: Value| {
        let run = running(&service, "keep");
        let m = service.state.lock().active("keep").cloned().unwrap();
        service.storage("keep", run, &m, method, params.as_object().unwrap())
    };
    assert_eq!(
        call("storage.set", json!({ "key": "k", "value": 1 })),
        ok(json!({ "ok": true }))
    );
    assert!(service.remove_plugin("keep"));
    write_plugin(dir.path(), "keep", manifest, &helper);
    service.rescan();
    approve(&service, "keep");
    assert_eq!(
        call("storage.get", json!({ "key": "k" })),
        ok(json!({ "found": false }))
    );
    service.stop_all();
}

#[test]
fn storage_get_says_whether_the_key_was_found_as_the_sdk_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = r#"{"manifest":2,"name":"keep","title":"Keep","permissions":{"storage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#;
    let helper = [("h.sh", "while read -r l <&3; do :; done\n")];
    write_plugin(dir.path(), "keep", manifest, &helper);
    let (service, _env) = service(dir.path());
    service.set_isolated(true);
    service.start();
    approve(&service, "keep");
    let call = |method: &str, params: Value| {
        let run = running(&service, "keep");
        let m = service.state.lock().active("keep").cloned().unwrap();
        service.storage("keep", run, &m, method, params.as_object().unwrap())
    };
    call("storage.set", json!({ "key": "k", "value": { "v": 1 } }));
    call("storage.set", json!({ "key": "empty", "value": null }));
    assert_eq!(
        call("storage.get", json!({ "key": "k" })),
        ok(json!({ "found": true, "value": { "v": 1 } }))
    );
    assert_eq!(
        call("storage.get", json!({ "key": "empty" })),
        ok(json!({ "found": true, "value": null }))
    );
    assert_eq!(
        call("storage.get", json!({ "key": "missing" })),
        ok(json!({ "found": false }))
    );
    service.stop_all();
}

#[test]
fn a_page_read_grant_ends_with_the_document_it_was_given_for() {
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "reader",
        r#"{"manifest":2,"name":"reader","title":"Reader","permissions":{"activePage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let store = ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("reads"),
    );
    let window = store
        .dispatch(ardia_state::Action::OpenWindow {
            kind: ardia_state::windows::WindowKind::Main,
            profile: None,
            url: Some("https://a.example/".into()),
            frame: None,
        })
        .unwrap()
        .window
        .unwrap();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(store.snapshot());
    *env.page_text.lock() = Some(json!({ "text": "words", "selection": "", "lang": "en" }));
    service.start();
    approve(&service, "reader");
    wait_for(|| {
        matches!(
            service.process_state("reader"),
            Some(ProcessState::Running { .. })
        )
    });
    let Some(ProcessState::Running { run }) = service.process_state("reader") else {
        unreachable!()
    };
    let manifest = service.state.lock().active("reader").cloned().unwrap();
    let read = |id: i64| service.read_active_page("reader", run, &manifest, &json!(id));
    let got = service
        .folders()
        .data_dir
        .join("PluginData/reader/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();

    service.note_gesture("reader", &window);
    env.navigate("https://b.example/");
    let refused = read(1).expect("refused at once");
    assert_eq!(refused["error"]["code"], "refused", "{refused}");

    service.note_gesture("reader", &window);
    *env.navigate_while_reading.lock() = Some("https://c.example/".into());
    assert!(read(2).is_none());
    wait_for(|| lines().contains(r#""id":2"#));
    assert!(
        lines().contains("The page changed since you used the plugin."),
        "{}",
        lines()
    );
    assert!(!lines().contains("words"), "{}", lines());

    service.note_gesture("reader", &window);
    *env.navigate_while_reading.lock() = Some("https://c.example/#part".into());
    assert!(read(3).is_none());
    wait_for(|| lines().contains(r#""id":3"#));
    assert!(lines().contains("words"), "{}", lines());
    service.stop_all();
}

#[test]
fn the_page_read_script_answers_through_the_engines_post() {
    let jsc =
        Path::new("/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc");
    if !jsc.exists() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let page = format!(
        r#"var document = {{ body: {{ innerText: "words" }}, documentElement: {{ lang: "en" }} }};
var window = {{ getSelection: function () {{ return "picked"; }} }};
var answered = [];
var run = (function(post){{'use strict';
{}
}});
run(function (kind, json) {{ answered.push([kind, json]); }});
print(JSON.stringify(answered));
"#,
        super::PAGE_READ_SCRIPT
    );
    let file = dir.path().join("page.js");
    std::fs::write(&file, page).unwrap();
    let out = std::process::Command::new(jsc).arg(&file).output().unwrap();
    let printed = String::from_utf8_lossy(&out.stdout);
    let answered: Value = serde_json::from_str(printed.trim()).unwrap_or(Value::Null);
    let first = answered.get(0).cloned().unwrap_or(Value::Null);
    assert_eq!(first[0], "result", "{printed}");
    let read: Value = serde_json::from_str(first[1].as_str().unwrap_or("null")).unwrap();
    assert_eq!(
        read,
        json!({ "text": "words", "selection": "picked", "lang": "en" })
    );
}

#[test]
fn a_page_read_grant_follows_the_engines_document_and_ends_when_the_plugin_is_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "reader",
        r#"{"manifest":2,"name":"reader","title":"Reader","permissions":{"activePage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (browser, window) = one_window_browser();
    let tab = browser.active_tab(window.as_str()).unwrap().id.clone();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(Arc::new(browser));
    *env.page_text.lock() = Some(json!({ "text": "words", "selection": "", "lang": "en" }));
    env.documents.lock().insert(tab.clone(), 1);
    service.start();
    approve(&service, "reader");
    let run = running(&service, "reader");
    let manifest = service.state.lock().active("reader").cloned().unwrap();
    let read = |id: i64| service.read_active_page("reader", run, &manifest, &json!(id));
    let got = service
        .folders()
        .data_dir
        .join("PluginData/reader/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();

    let replied = |id: &str, says: &str| {
        lines()
            .lines()
            .any(|line| line.contains(&format!(r#""id":{id},"#)) && line.contains(says))
    };

    *env.engine_thread.lock() = Some(std::thread::current().id());
    service.note_gesture("reader", &window);
    let from_the_reader_thread = std::thread::scope(|s| {
        s.spawn(|| service.read_active_page("reader", run, &manifest, &json!(5)))
            .join()
            .unwrap()
    });
    assert!(
        from_the_reader_thread.is_none(),
        "{from_the_reader_thread:?}"
    );
    wait_for(|| lines().contains(r#""id":5"#));
    assert!(replied("5", r#""text":"words""#), "{}", lines());

    service.note_gesture("reader", &window);
    env.documents.lock().insert(tab, 2);
    let evaluated = *env.evaluations.lock();
    assert!(read(1).is_none());
    wait_for(|| lines().contains(r#""id":1"#));
    assert!(
        replied("1", "The page changed since you used the plugin."),
        "{}",
        lines()
    );
    assert_eq!(
        *env.evaluations.lock(),
        evaluated,
        "the page script never starts on a document the plugin wasn't used on"
    );

    service.note_gesture("reader", &window);
    *env.commit_while_reading.lock() = Some(3);
    assert!(read(2).is_none());
    wait_for(|| lines().contains(r#""id":2"#));
    assert!(
        replied("2", "The page changed since you used the plugin."),
        "{}",
        lines()
    );
    assert!(!replied("2", "words"), "{}", lines());

    service.note_gesture("reader", &window);
    assert!(service.turn_plugin_off("reader"));
    assert!(service.turn_on_approved_plugin("reader"));
    let run = running(&service, "reader");
    let manifest = service.state.lock().active("reader").cloned().unwrap();
    let after = service
        .read_active_page("reader", run, &manifest, &json!(4))
        .expect("refused at once");
    assert_eq!(after["error"]["code"], "refused", "{after}");

    service.stop_all();
}

#[test]
fn a_page_read_answers_with_the_text_only_while_the_plugin_is_still_approved() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "reader",
        r#"{"manifest":2,"name":"reader","title":"Reader","permissions":{"activePage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (browser, window) = one_window_browser();
    let tab = browser.active_tab(window.as_str()).unwrap().id.clone();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(Arc::new(browser));
    *env.page_text.lock() = Some(json!({ "text": "words", "selection": "", "lang": "en" }));
    env.documents.lock().insert(tab, 1);
    service.start();
    approve(&service, "reader");
    let run = running(&service, "reader");
    let manifest = service.state.lock().active("reader").cloned().unwrap();
    let got = service
        .folders()
        .data_dir
        .join("PluginData/reader/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();

    service.note_gesture("reader", &window);
    let withdrawing = service.clone();
    env.on_document_reads.lock().extend([
        None,
        Some(Box::new(move || {
            if let Some(listing) = withdrawing.state.lock().listings.get_mut("reader") {
                listing.hash = Some("withdrawn".into());
            }
        }) as Box<dyn FnOnce() + Send>),
    ]);
    assert!(
        service
            .read_active_page("reader", run, &manifest, &json!(7))
            .is_none()
    );
    wait_for(|| lines().contains(r#""id":7"#));
    assert!(
        lines().contains("The plugin stopped while the page was being read."),
        "{}",
        lines()
    );
    assert!(!lines().contains("words"), "{}", lines());

    service.stop_all();
}

#[test]
fn a_page_read_grant_ends_with_a_reload_or_a_tab_switch() {
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "reader",
        r#"{"manifest":2,"name":"reader","title":"Reader","permissions":{"activePage":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[("h.sh", "while read -r l <&3; do :; done\n")],
    );
    let store = ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("grants"),
    );
    let window = store
        .dispatch(ardia_state::Action::OpenWindow {
            kind: ardia_state::windows::WindowKind::Main,
            profile: None,
            url: Some("https://a.example/".into()),
            frame: None,
        })
        .unwrap()
        .window
        .unwrap();
    let first = store
        .snapshot()
        .active_tab(window.as_str())
        .unwrap()
        .id
        .clone();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(store.snapshot());
    service.start();
    approve(&service, "reader");
    let run = running(&service, "reader");
    let manifest = service.state.lock().active("reader").cloned().unwrap();
    let refused = |id: i64| {
        service
            .read_active_page("reader", run, &manifest, &json!(id))
            .is_some_and(|body| body["error"]["code"] == "refused")
    };
    service.note_page_commit(&first, "https://a.example/", 1, true);

    service.note_gesture("reader", &window);
    service.note_page_commit(&first, "https://a.example/", 2, true);
    assert!(refused(1));

    service.note_gesture("reader", &window);
    service.note_page_commit(&first, "https://a.example/#part", 2, false);
    assert!(!refused(2));

    service.note_gesture("reader", &window);
    store
        .dispatch(ardia_state::Action::NewTab {
            window,
            tab: ardia_state::NewTab {
                url: Some("https://b.example/".into()),
                ..ardia_state::NewTab::default()
            },
        })
        .unwrap();
    *env.browser.lock() = Some(store.snapshot());
    service.state_changed();
    store
        .dispatch(ardia_state::Action::ActivateTab { tab: first })
        .unwrap();
    *env.browser.lock() = Some(store.snapshot());
    service.state_changed();
    assert!(refused(3));
    service.stop_all();
}

fn one_window_browser() -> (ardia_state::BrowserState, WindowId) {
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let store = ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("plugin-tests"),
    );
    let window = store
        .dispatch(ardia_state::Action::OpenWindow {
            kind: ardia_state::windows::WindowKind::Main,
            profile: None,
            url: Some("https://a.example/".into()),
            frame: None,
        })
        .unwrap()
        .window
        .unwrap();
    ((*store.snapshot()).clone(), window)
}

#[test]
fn navigation_and_download_subscribers_get_their_events() {
    let _serial = crate::telemetry::test_client::serial();
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "watch",
        r#"{"manifest":2,"name":"watch","title":"Watch","permissions":{"tabs":"read","state":{"events":["navigation","downloads"]}},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(Arc::new(one_window_browser().0));
    service.start();
    approve(&service, "watch");
    wait_for(|| {
        matches!(
            service.process_state("watch"),
            Some(ProcessState::Running { .. })
        )
    });
    let Some(ProcessState::Running { run }) = service.process_state("watch") else {
        unreachable!()
    };
    let got = service
        .folders()
        .data_dir
        .join("PluginData/watch/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    service.handle_line(
        "watch",
        run,
        r#"{"id":1,"method":"state.subscribe","params":{"topics":["navigation","downloads"]}}"#,
    );
    wait_for(|| lines().contains("state.downloads"));
    assert!(!lines().contains("state.navigation"), "{}", lines());
    env.navigate("https://b.example/page?token=1#top");
    let tab = env
        .browser
        .lock()
        .as_ref()
        .unwrap()
        .tabs
        .keys()
        .next()
        .unwrap()
        .clone();
    service.note_page_commit(&tab, "https://b.example/page?token=1#top", 3, true);
    {
        let mut browser = env.browser.lock();
        let mut next = (**browser.as_ref().unwrap()).clone();
        let saved: ardia_state::downloads::Download = serde_json::from_value(json!({
            "id": "d1", "state": "finished", "url": "https://d.example/f.zip?k=1",
            "filename": "/Users/me/Downloads/f.zip", "received": 5, "total": 5
        }))
        .unwrap();
        next.downloads = Arc::new(ardia_state::downloads::DownloadList::from_saved(vec![
            saved,
        ]));
        *browser = Some(Arc::new(next));
    }
    service.state_changed();
    wait_for(|| lines().contains("state.navigation") && lines().contains("f.zip"));
    let text = lines();
    assert!(text.contains(r#""url":"https://b.example/page""#), "{text}");
    assert!(text.contains(r#""sameDocument":false"#), "{text}");
    assert!(text.contains(r#""filename":"f.zip""#), "{text}");
    assert!(!text.contains("/Users/me"), "{text}");
    service.stop_all();
}

#[test]
fn a_state_event_that_cant_be_sent_is_counted_as_dropped() {
    let _started = crate::telemetry::test_client::start(true);
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "watch",
        r#"{"manifest":2,"name":"watch","title":"Watch","permissions":{"tabs":"read","state":{"events":["downloads"]}},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\nexec sleep 30\n",
        )],
    );
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(Arc::new(one_window_browser().0));
    service.start();
    approve(&service, "watch");
    let run = running(&service, "watch");
    let got = service
        .folders()
        .data_dir
        .join("PluginData/watch/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    service.handle_line(
        "watch",
        run,
        r#"{"id":1,"method":"state.subscribe","params":{"topics":["downloads"]}}"#,
    );
    wait_for(|| lines().contains("state.downloads") && !service.state.lock().flushing);
    let dropped = || {
        ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref())
            .get("plugin_state_events_dropped")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    assert_eq!(dropped(), 0);
    service
        .state
        .lock()
        .running_of("watch", run)
        .unwrap()
        .close();
    service.state.lock().flushing = true;
    {
        let mut browser = env.browser.lock();
        let mut next = (**browser.as_ref().unwrap()).clone();
        let saved: ardia_state::downloads::Download = serde_json::from_value(json!({
            "id": "d1", "state": "finished", "url": "https://d.example/f.zip",
            "filename": "/tmp/f.zip", "received": 5, "total": 5
        }))
        .unwrap();
        next.downloads = Arc::new(ardia_state::downloads::DownloadList::from_saved(vec![
            saved,
        ]));
        *browser = Some(Arc::new(next));
    }
    service.state_changed();
    service.flush_state();
    assert_eq!(
        service.process_state("watch"),
        Some(ProcessState::Running { run })
    );
    assert_eq!(dropped(), 1);
    service.stop_all();
}

#[test]
fn a_navigation_burst_goes_out_in_bounded_frames_counted_by_each_commits_consent() {
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let started = crate::telemetry::test_client::start(true);
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "watch",
        r#"{"manifest":2,"name":"watch","title":"Watch","permissions":{"tabs":"read","fullUrls":true,"state":{"events":["navigation"]}},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let store = ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("bursts"),
    );
    let window = store
        .dispatch(ardia_state::Action::OpenWindow {
            kind: ardia_state::windows::WindowKind::Main,
            profile: None,
            url: Some("https://a.example/".into()),
            frame: None,
        })
        .unwrap()
        .window
        .unwrap();
    let tabs: Vec<TabId> = (0..41)
        .map(|i| {
            store
                .dispatch(ardia_state::Action::NewTab {
                    window: window.clone(),
                    tab: ardia_state::NewTab {
                        url: Some(format!("https://t{i}.example/")),
                        ..ardia_state::NewTab::default()
                    },
                })
                .unwrap()
                .tab
                .unwrap()
        })
        .collect();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(store.snapshot());
    service.start();
    approve(&service, "watch");
    let run = running(&service, "watch");
    let got = service
        .folders()
        .data_dir
        .join("PluginData/watch/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    service.handle_line(
        "watch",
        run,
        r#"{"id":1,"method":"state.subscribe","params":{"topics":["navigation"]}}"#,
    );
    wait_for(|| lines().contains(r#""id":1"#) && !service.state.lock().flushing);
    let events = |consent: Option<&ardia_telemetry::Consent>| {
        ardia_telemetry::counts::take(consent)
            .get("plugin_state_events")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let frames = |text: &str| -> Vec<(usize, Vec<String>)> {
        text.lines()
            .filter(|l| l.contains("state.navigation"))
            .filter_map(|l| {
                serde_json::from_str::<Value>(l)
                    .ok()
                    .map(|event| (l, event))
            })
            .map(|(l, event)| {
                let urls = event["data"]["commits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c["url"].as_str().unwrap().to_owned())
                    .collect();
                (l.len() + 1, urls)
            })
            .collect()
    };
    let flush_until = |want: usize| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            service.flush_state();
            let shown: usize = frames(&lines()).iter().map(|(_, u)| u.len()).sum();
            if shown >= want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "only {shown} of {want} commits arrived"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let long = "p".repeat(8000);
    service.state.lock().flushing = true;
    started
        .client
        .set_sharing(false, ardia_telemetry::SharingSource::Settings, None);
    for (i, tab) in tabs.iter().take(40).enumerate() {
        service.note_page_commit(tab, &format!("https://t{i}.example/{long}"), 2, true);
    }
    started
        .client
        .set_sharing(true, ardia_telemetry::SharingSource::Settings, None);
    let next = ardia_telemetry::consent_now();
    events(next.as_ref());
    service.note_page_commit(&tabs[40], "https://t40.example/on", 2, true);
    flush_until(41);
    let sent = frames(&lines());
    assert!(sent.len() >= 2, "{} frames", sent.len());
    assert!(
        sent.iter().all(|(bytes, _)| *bytes <= 256 * 1024),
        "{:?}",
        sent.iter().map(|(b, _)| b).collect::<Vec<_>>()
    );
    assert_eq!(sent.iter().flat_map(|(_, u)| u).count(), 41);
    let with_on = sent
        .iter()
        .filter(|(_, u)| u.iter().any(|url| url == "https://t40.example/on"))
        .count();
    assert_eq!(events(next.as_ref()), with_on as u64);

    service.state.lock().flushing = true;
    started
        .client
        .set_sharing(false, ardia_telemetry::SharingSource::Settings, None);
    service.note_page_commit(&tabs[0], "https://t0.example/off-again", 3, true);
    started
        .client
        .set_sharing(true, ardia_telemetry::SharingSource::Settings, None);
    let later = ardia_telemetry::consent_now();
    events(later.as_ref());
    flush_until(42);
    assert_eq!(events(later.as_ref()), 0);
    service.stop_all();
}

#[test]
fn plugins_hear_commits_from_link_tabs_webkit_reloads_and_never_a_pending_address() {
    let _serial = crate::telemetry::test_client::serial();
    use ardia_engine::{BrowserEngine, EngineEvent, MockBrowserEngine};
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "watch",
        r#"{"manifest":2,"name":"watch","title":"Watch","permissions":{"tabs":"read","fullUrls":true,"state":{"events":["navigation"]}},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let store = Arc::new(ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("plugin-commits"),
    ));
    let mock = Arc::new(MockBrowserEngine::started());
    let engine: Arc<dyn BrowserEngine> = mock.clone();
    let app = crate::coordinator::AppCoordinator::new(
        store,
        engine,
        crate::coordinator::CoordinatorConfig::default(),
    );
    app.set_waker(|| {});
    app.start();
    let pump = || {
        for _ in 0..12 {
            if app.pump().rounds == 0 && app.poll_parked() == 0 {
                break;
            }
        }
    };
    pump();
    let data = std::fs::canonicalize(dir.path()).unwrap();
    let service = PluginService::new(
        PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: Vec::new(),
        },
        Arc::new(crate::plugins::CoordinatorEnv::new(app.weak())),
    );
    *app.plugins.lock() = Some(service.clone());
    service.set_isolated(true);
    service.start();
    approve(&service, "watch");
    let run = running(&service, "watch");
    let got = data.join("PluginData/watch/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    service.handle_line(
        "watch",
        run,
        r#"{"id":1,"method":"state.subscribe","params":{"topics":["navigation"]}}"#,
    );
    wait_for(|| lines().contains(r#""id":1"#));
    let commits = || -> Vec<String> {
        lines()
            .lines()
            .filter(|l| l.contains("state.navigation"))
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|event| {
                event["data"]["commits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c["url"].as_str().unwrap_or_default().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let settle = |want: &dyn Fn(&[String]) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            pump();
            if want(&commits()) {
                return;
            }
            assert!(Instant::now() < deadline, "{:?}", commits());
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    let state = app.store().snapshot();
    let window = state.window_order[0].clone();
    let opener = state.active_tab(window.as_str()).unwrap().id.clone();
    let engine_window = app.engine_window(&window).unwrap();
    let engine_opener = app.engine_tab(&opener).unwrap();
    let link = mock
        .simulate_link_tab(engine_window, engine_opener, "background_tab")
        .unwrap();
    pump();
    assert!(app.state_tab(link).is_none());
    mock.set_page(link, "https://link.example/first", false)
        .unwrap();
    mock.emit(EngineEvent::DocumentCommitted { tab: link });
    settle(&|c| c.iter().any(|u| u == "https://link.example/first"));

    let page = app
        .dispatch_action(ardia_state::Action::NewTab {
            window,
            tab: ardia_state::NewTab {
                url: Some("https://committed.example/".into()),
                background: true,
                ..ardia_state::NewTab::default()
            },
        })
        .unwrap()
        .tab
        .unwrap();
    pump();
    let engine_page = app.engine_tab(&page).unwrap();
    settle(&|c| c.iter().any(|u| u == "https://committed.example/"));
    mock.set_page(engine_page, "https://pending.example/", true)
        .unwrap();
    mock.emit(EngineEvent::DocumentCommitted { tab: engine_page });
    pump();
    service.flush_state();
    assert!(
        !commits().iter().any(|u| u == "https://pending.example/"),
        "{:?}",
        commits()
    );

    let before = commits()
        .iter()
        .filter(|u| *u == "https://webkit.example/")
        .count();
    for _ in 0..2 {
        app.note_plugin_webkit_commit(&opener);
        app.note_plugin_webkit_navigation(&opener, "https://webkit.example/");
        service.flush_state();
    }
    settle(&|c| c.iter().filter(|u| *u == "https://webkit.example/").count() >= before + 2);
    service.stop_all();
}

#[test]
fn subscriptions_end_with_the_run_that_made_them() {
    let _serial = crate::telemetry::test_client::serial();
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "watch",
        r#"{"manifest":2,"name":"watch","title":"Watch","permissions":{"tabs":"read","state":{"events":["tabs"]}},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[("h.sh", "while read -r l <&3; do :; done\n")],
    );
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(Arc::new(one_window_browser().0));
    service.start();
    approve(&service, "watch");
    let run = running(&service, "watch");
    let subscribe = |run: u64| {
        service.handle_line(
            "watch",
            run,
            r#"{"id":1,"method":"state.subscribe","params":{"topics":["tabs"]}}"#,
        )
    };
    subscribe(run);
    assert!(
        service
            .state
            .lock()
            .subscriptions
            .contains_key(&("watch".into(), run))
    );
    service.restart_plugin("watch");
    let next = running(&service, "watch");
    assert_ne!(next, run);
    assert!(service.state.lock().subscriptions.is_empty());
    subscribe(next);
    service
        .state
        .lock()
        .subscriptions
        .insert(("watch".into(), run), Subscription::default());
    service.flush_state();
    let keys: Vec<(String, u64)> = service.state.lock().subscriptions.keys().cloned().collect();
    assert_eq!(keys, vec![("watch".to_owned(), next)]);
    service.stop_all();
}

fn http_server(answer: String) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (port, hits)
}

#[test]
fn net_fetch_keeps_loopback_for_isolated_instances_and_checks_redirects() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "net",
        r#"{"manifest":2,"name":"net","title":"Net","permissions":{"network":"*"},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (service, _env) = service(dir.path());
    service.start();
    approve(&service, "net");
    wait_for(|| {
        matches!(
            service.process_state("net"),
            Some(ProcessState::Running { .. })
        )
    });
    let Some(ProcessState::Running { run }) = service.process_state("net") else {
        unreachable!()
    };
    let got = service
        .folders()
        .data_dir
        .join("PluginData/net/home/got.txt");
    let lines = || std::fs::read_to_string(&got).unwrap_or_default();
    let (landing, landed) =
        http_server("HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".into());
    let (start, started) = http_server(format!(
        "HTTP/1.1 302 Found\r\nlocation: http://localhost:{landing}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    ));
    let mut manifest = service.state.lock().active("net").cloned().unwrap();
    manifest.permissions.network = Network::Hosts(vec!["127.0.0.1".into()]);
    let fetch = |id: i64, port: u16| {
        let params = json!({ "url": format!("http://127.0.0.1:{port}/") });
        service.net_fetch(
            "net",
            run,
            &manifest,
            &json!(id),
            params.as_object().unwrap(),
        )
    };
    let refused = fetch(1, start).expect("refused at once");
    assert_eq!(refused["error"]["code"], "refused", "{refused}");
    service.set_isolated(true);
    assert!(fetch(2, start).is_none());
    wait_for(|| lines().contains(r#""id":2"#));
    assert!(
        lines().contains("it redirected to an address it may not reach"),
        "{}",
        lines()
    );
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(landed.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(fetch(3, landing).is_none());
    wait_for(|| lines().contains(r#""id":3"#));
    assert!(lines().contains(r#""status":200"#), "{}", lines());
    assert!(
        lines().contains(r#""statusText":"no error""#),
        "{}",
        lines()
    );
    let params = json!({ "url": format!("http://127.0.0.1:{landing}/"), "timeoutMs": 10 });
    let refused = service
        .net_fetch(
            "net",
            run,
            &manifest,
            &json!(4),
            params.as_object().unwrap(),
        )
        .expect("refused at once");
    assert_eq!(refused["error"]["code"], "bad_request", "{refused}");
    service.stop_all();
}

#[test]
fn a_main_plugin_renders_through_the_quickjs_host() {
    if std::env::var_os(process::HOST_ENV).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "js",
        r#"{"manifest":2,"name":"js","title":"JS","main":"dist/index.js",
        "contributes":{"sidebarViews":[{"id":"list","title":"List"}]}}"#,
        &[(
            "dist/index.js",
            r#"__ardiaBridge.onLine((line) => {
  const m = JSON.parse(line);
  if (m.surface === "mount") __ardiaBridge.send(JSON.stringify({ id: 2, method: "surface.render", params: { surfaceId: m.surfaceId, tree: { type: "List", children: [{ type: "ListItem", props: { title: "From JS" }, children: [] }] } } }));
});
__ardiaBridge.send(JSON.stringify({ id: 1, method: "ready" }));
"#,
        )],
    );
    let (service, _env) = service(dir.path());
    service.start();
    approve(&service, "js");
    PluginHost::mount_surface(
        service.as_ref(),
        SurfaceMount {
            plugin: "js".into(),
            instance: "list#9".into(),
            view: "list".into(),
            kind: SurfaceKind::Sidebar,
            window: WindowId::new("w1"),
            context: Map::new(),
        },
    );
    wait_for(|| PluginHost::surface_tree(service.as_ref(), "js", "list#9").is_some());
    let tree = PluginHost::surface_tree(service.as_ref(), "js", "list#9").unwrap();
    assert_eq!(
        tree.nodes().next().unwrap().props["title"],
        json!("From JS")
    );
    service.stop_all();
}

#[test]
fn secrets_and_run_need_their_permissions() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "vault",
        r#"{"manifest":2,"name":"vault","title":"Vault","permissions":{"secrets":true,"commands":true},"sidecar":{"run":["/bin/sh","h.sh"]}}"#,
        &[(
            "h.sh",
            "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
        )],
    );
    let (service, _env) = service(dir.path());
    service.start();
    approve(&service, "vault");
    wait_for(|| {
        matches!(
            service.process_state("vault"),
            Some(ProcessState::Running { .. })
        )
    });
    let Some(ProcessState::Running { run }) = service.process_state("vault") else {
        unreachable!()
    };
    service.handle_line(
        "vault",
        run,
        r#"{"id":1,"method":"secrets.set","params":{"key":"token","value":"s3"}}"#,
    );
    service.handle_line(
        "vault",
        run,
        r#"{"id":2,"method":"secrets.get","params":{"key":"token"}}"#,
    );
    service.handle_line(
        "vault",
        run,
        r#"{"id":3,"method":"run","params":{"command":"newTab"}}"#,
    );
    service.handle_line("vault", run, r#"{"id":4,"method":"workspace"}"#);
    service.handle_line("vault", run, r#"{"id":5,"method":"tabs.readActivePage"}"#);
    let got = service
        .folders()
        .data_dir
        .join("PluginData/vault/home/got.txt");
    wait_for(|| std::fs::read_to_string(&got).is_ok_and(|t| t.lines().count() >= 5));
    let text = std::fs::read_to_string(&got).unwrap();
    assert!(text.contains(r#"{"id":2,"result":"s3"}"#), "{text}");
    assert!(
        text.contains(r#"{"id":3,"result":{"ran":"run"}}"#),
        "{text}"
    );
    assert!(
        text.contains("workspace needs the workspace permission"),
        "{text}"
    );
    assert!(text.contains("activePage permission"), "{text}");
    let stored =
        std::fs::read_to_string(service.folders().data_dir.join("Plugin Secrets.json")).unwrap();
    assert!(stored.contains("ardia.plugin.vault.token"));
    service.stop_all();
}

#[test]
fn omnibox_rows_are_cleaned_capped_and_checked() {
    let rows = sanitized_rows(&json!({ "suggestions": [
        { "title": "  Docs\u{202e}  ", "url": "https://example.com/a", "subtitle": "Sub", "icon": "book.fill", "badge": "New" },
        { "title": "No url" },
        { "title": "Bad url", "url": "javascript:alert(1)" },
        { "title": "   ", "url": "https://example.com/b" },
        { "title": "Bad icon", "url": "https://example.com/c", "icon": "Not An Icon!" },
        "not a row"
    ] }));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].title, "Docs");
    assert_eq!(rows[0].url, "https://example.com/a");
    assert_eq!(rows[0].subtitle.as_deref(), Some("Sub"));
    assert_eq!(rows[0].icon.as_deref(), Some("book.fill"));
    assert_eq!(rows[1].icon, None);
    let many: Vec<Value> = (0..20)
        .map(|i| json!({ "title": format!("R{i}"), "url": format!("https://example.com/{i}") }))
        .collect();
    assert_eq!(sanitized_rows(&Value::Array(many)).len(), OMNIBOX_ROWS);
    assert_eq!(sanitized_rows(&json!("nope")), Vec::new());
    assert_eq!(
        sanitized_rows(&json!([{ "title": "T".repeat(300), "url": "https://example.com" }]))[0]
            .title
            .chars()
            .count(),
        120
    );
}

const OMNIBOX_PLUGIN: &str = r#"{"manifest":2,"name":"finder","title":"Finder","main":"dist/index.js","permissions":{"storage":true},
"contributes":{"omnibox":[{"id":"docs","title":"Docs","keyword":"d"},{"id":"all","title":"All","global":true}]}}"#;

const OMNIBOX_MAIN: &str = r#"let n = 10;
const seen = (text) => __ardiaBridge.send(JSON.stringify({ id: n++, method: "storage.set", params: { key: "seen" + n, value: text } }));
__ardiaBridge.onLine((line) => {
  const m = JSON.parse(line);
  if (m.cancel) {
    seen("cancel:" + m.call);
    return;
  }
  if (m.kind !== "omnibox") return;
  seen([m.name, m.input.length, m.caller.kind, m.deadline > 0].join("|"));
  if (m.input.startsWith("slow")) return;
  __ardiaBridge.send(JSON.stringify({ id: n++, method: "result", params: { call: m.call, result: { suggestions: [
    { title: "Hit " + m.input.slice(0, 5), url: "https://example.com/?q=1", badge: "B" },
    { title: "Dropped", url: "file:///etc/passwd" }
  ] } } }));
});
__ardiaBridge.send(JSON.stringify({ id: 1, method: "ready" }));
"#;

fn take_rows(
    rows: &mut futures::channel::oneshot::Receiver<
        Vec<ardia_state::omnibox::providers::ProviderRow>,
    >,
) -> Vec<ardia_state::omnibox::providers::ProviderRow> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(got)) = rows.try_recv() {
            return got;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn unknown_omnibox_providers_answer_empty_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _env) = service(dir.path());
    service.start();
    assert!(PluginHost::omnibox_providers(service.as_ref(), &WindowId::new("w1")).is_empty());
    let mut rows = PluginHost::query_omnibox_provider(service.as_ref(), "plugin:none:docs", "q");
    assert_eq!(rows.try_recv().unwrap(), Some(Vec::new()));
    let mut rows = PluginHost::query_omnibox_provider(service.as_ref(), "docs", "q");
    assert_eq!(rows.try_recv().unwrap(), Some(Vec::new()));
}

#[test]
fn omnibox_providers_query_time_out_and_cancel_through_the_quickjs_host() {
    if std::env::var_os(process::HOST_ENV).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "finder",
        OMNIBOX_PLUGIN,
        &[("dist/index.js", OMNIBOX_MAIN)],
    );
    let (service, _env) = service(dir.path());
    service.start();
    approve(&service, "finder");
    let seen = || {
        service
            .folders()
            .data_folder("finder")
            .and_then(|path| std::fs::read_to_string(path.join("storage.json")).ok())
            .unwrap_or_default()
    };
    let window = WindowId::new("w1");
    let providers = PluginHost::omnibox_providers(service.as_ref(), &window);
    assert_eq!(
        providers,
        vec![
            ardia_state::omnibox::providers::PluginProvider {
                id: "plugin:finder:docs".into(),
                title: "Docs".into(),
                keyword: Some("d".into()),
                global: false,
            },
            ardia_state::omnibox::providers::PluginProvider {
                id: "plugin:finder:all".into(),
                title: "All".into(),
                keyword: None,
                global: true,
            },
        ]
    );
    assert!(PluginHost::omnibox_providers(service.as_ref(), &WindowId::new("private")).is_empty());

    let long = "x".repeat(900);
    let mut rows =
        PluginHost::query_omnibox_provider(service.as_ref(), "plugin:finder:docs", &long);
    let got = take_rows(&mut rows);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].title, "Hit xxxxx");
    assert_eq!(got[0].url, "https://example.com/?q=1");
    wait_for(|| seen().contains("docs|500|host|true"));

    let started = Instant::now();
    let mut rows =
        PluginHost::query_omnibox_provider(service.as_ref(), "plugin:finder:all", "slow");
    assert!(take_rows(&mut rows).is_empty());
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(1400) && waited < Duration::from_secs(4),
        "{waited:?}"
    );
    wait_for(|| seen().matches("cancel:").count() == 1);

    let rows =
        PluginHost::query_omnibox_provider(service.as_ref(), "plugin:finder:all", "slow again");
    wait_for(|| !service.state.lock().calls.is_empty());
    let dropped = Instant::now();
    drop(rows);
    wait_for(|| service.state.lock().calls.is_empty());
    assert!(dropped.elapsed() < Duration::from_millis(1000));
    wait_for(|| seen().matches("cancel:").count() == 2);
    service.stop_all();
}

mod official_installs {
    use super::*;
    use crate::plugins::official::tests::{good_archive, pin_entry};
    use ardia_ui::host::OfficialPluginState;
    use ardia_ui::plugins::model::ConsentVerb;

    fn official_service(root: &Path, archive: &[u8]) -> (Arc<PluginService>, Arc<FakeEnv>) {
        let env = Arc::new(FakeEnv::default());
        let data = std::fs::canonicalize(root).unwrap();
        let entry = pin_entry("kit", archive);
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join(entry.file.as_deref().unwrap()), archive).unwrap();
        let folders = PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: vec![entry],
        };
        let service = PluginService::new(folders, env.clone());
        service.set_official_source(Some(source));
        service.start();
        (service, env)
    }

    fn state_of(service: &PluginService) -> OfficialPluginState {
        service.official_plugins()[0].state
    }

    fn reply(
        mut rx: futures::channel::oneshot::Receiver<Result<(), String>>,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match rx.try_recv() {
                Ok(Some(result)) => return result,
                Ok(None) => {}
                Err(_) => panic!("dropped"),
            }
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn asked(service: &PluginService) -> ConsentRequest {
        wait_for(|| PluginHost::consent(service).is_some());
        PluginHost::consent(service).unwrap()
    }

    #[test]
    fn an_official_theme_rewritten_with_its_size_and_time_kept_is_refused_and_counted() {
        use crate::plugins::official::tests::{Entry, file, gz, manifest, tar};
        use std::os::unix::fs::PermissionsExt;
        let _started = crate::telemetry::test_client::start(true);
        let dir = tempfile::tempdir().unwrap();
        let text = manifest(
            "kit",
            "1.0.0",
            r#","contributes":{"themes":[{"id":"t","title":"T","file":"themes/t.json"}]}"#,
        );
        let folder = |path| Entry {
            path,
            body: b"",
            mode: 0o755,
            kind: b'5',
        };
        let archive = gz(&tar(&[
            folder("kit/"),
            file("kit/plugin.json", text.as_bytes()),
            folder("kit/themes/"),
            file("kit/themes/t.json", br##"{"dark":{"accent":"#010203"}}"##),
        ]));
        let (service, _env) = official_service(dir.path(), &archive);
        let rx = service.install_official("kit");
        let request = asked(&service);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        assert_eq!(reply(rx), Ok(()));
        wait_for(|| service.theme_mark("kit", "t").is_some());
        assert!(
            service
                .theme_text("kit", "t")
                .unwrap()
                .1
                .contains("#010203")
        );
        let sha = crate::plugins::official::tests::sha(&archive);
        let copy = service.official_store().copy_path("kit", &sha);
        let theme = copy.join("themes/t.json");
        let before = std::fs::metadata(&theme).unwrap();
        let writable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(copy.join("themes"), writable.clone()).unwrap();
        std::fs::set_permissions(&theme, writable).unwrap();
        std::fs::write(&theme, br##"{"dark":{"accent":"#FFFFFF"}}"##).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&theme)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(before.accessed().unwrap())
                    .set_modified(before.modified().unwrap()),
            )
            .unwrap();
        assert!(crate::plugins::official::seal(&copy));
        let consent = ardia_telemetry::consent_now();
        let _ = ardia_telemetry::counts::take(consent.as_ref());
        assert_eq!(
            service.theme_text("kit", "t"),
            Err("kit/themes/t.json doesn't match the download this Ardia trusts".to_owned())
        );
        assert_eq!(
            ardia_telemetry::counts::take(consent.as_ref()).get("plugin_theme_files_mismatched"),
            Some(&json!(1))
        );
    }

    #[test]
    fn installing_fetches_asks_then_activates_on_approval() {
        let dir = tempfile::tempdir().unwrap();
        let archive = good_archive("kit");
        let (service, _env) = official_service(dir.path(), &archive);
        let shown = service.official_plugins();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].state, OfficialPluginState::Available);
        assert_eq!(shown[0].title, "Kit");
        assert_eq!(shown[0].blurb, "Tools.");
        assert_eq!(shown[0].icon, "shippingbox");
        assert_eq!(shown[0].version.as_deref(), Some("1.0.0"));
        let rx = service.install_official("kit");
        let joined = service.install_official("kit");
        let request = asked(&service);
        assert!(!request.changed, "a first install must be confirmable");
        assert_eq!(
            service.official_install_progress("kit"),
            Some(ardia_ui::host::OfficialInstallPhase::Asking)
        );
        assert_eq!(request.name, "kit");
        assert_eq!(request.owner, ConsentOwner::Settings);
        assert_eq!(request.verb, ConsentVerb::Install);
        assert_eq!(service.official_plugins()[0].blurb, "A kit.");
        assert_eq!(state_of(&service), OfficialPluginState::Available);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        assert_eq!(reply(rx), Ok(()));
        assert_eq!(reply(joined), Ok(()));
        assert_eq!(service.official_install_progress("kit"), None);
        assert_eq!(state_of(&service), OfficialPluginState::Installed);
        assert!(PluginHost::consent(service.as_ref()).is_none());
        let sha = crate::plugins::official::tests::sha(&archive);
        assert_eq!(service.official_store().active_sha("kit"), Some(sha));
        let records = read_records(&service.folders().data_dir);
        assert_eq!(records["kit"].approved, Some(request.hash));
        assert!(records["kit"].enabled);
        assert_eq!(reply(service.install_official("kit")), Ok(()));
        assert!(PluginHost::consent(service.as_ref()).is_none());
    }

    #[test]
    fn an_installed_official_plugin_can_be_removed_from_settings() {
        let dir = tempfile::tempdir().unwrap();
        let archive = good_archive("kit");
        let (service, _env) = official_service(dir.path(), &archive);
        let rx = service.install_official("kit");
        let request = asked(&service);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        assert_eq!(reply(rx), Ok(()));
        let folder = service.official_store().plugin_folder("kit");
        let sha = crate::plugins::official::tests::sha(&archive);
        assert!(crate::plugins::official::is_sealed(&folder.join(&sha)));
        let confirmed = service.removal_identity("kit").unwrap();
        assert!(confirmed.official);
        let removal = service.remove_confirmed("kit", &confirmed);
        assert!(removal.removed, "{removal:?}");
        assert_eq!(removal.reason, None);
        assert!(std::fs::symlink_metadata(&folder).is_err());
        assert_eq!(state_of(&service), OfficialPluginState::Available);
    }

    fn sidecar_archive() -> Vec<u8> {
        use crate::plugins::official::tests::{Entry, file, gz, manifest, tar};
        let text = manifest("kit", "1.0.0", r#","sidecar":{"run":["bin/tool"]}"#);
        gz(&tar(&[
            file("kit/plugin.json", text.as_bytes()),
            Entry {
                path: "kit/bin/tool",
                body: b"#!/bin/sh\necho hi\n",
                mode: 0o755,
                kind: b'0',
            },
        ]))
    }

    #[test]
    fn an_official_sidecar_launches_from_its_checked_copy_and_never_once_its_entry_changed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let archive = sidecar_archive();
        let (service, _env) = official_service(dir.path(), &archive);
        let rx = service.install_official("kit");
        let request = asked(&service);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        assert_eq!(reply(rx), Ok(()));
        let (listing, manifest) = {
            let state = service.state.lock();
            (
                state.listings["kit"].clone(),
                state.active("kit").cloned().expect("kit is on"),
            )
        };
        let hash = listing.hash.clone().unwrap();
        let copy = std::fs::canonicalize(&listing.folder).unwrap();
        let launch = service.launch_spec(&listing, &manifest, &hash).unwrap();
        let tool = copy.join("bin/tool").to_string_lossy().into_owned();
        assert_eq!(launch.launched, tool);
        assert_eq!(launch.sandbox.program, tool);
        assert_eq!(launch.sandbox.plugin, copy.to_string_lossy());
        assert_eq!(launch.cwd, copy);
        let entry = copy.join("bin/tool");
        let before = std::fs::metadata(&entry).unwrap();
        std::fs::set_permissions(copy.join("bin"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&entry, b"#!/bin/sh\necho no\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&entry)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(before.accessed().unwrap())
                    .set_modified(before.modified().unwrap()),
            )
            .unwrap();
        assert!(crate::plugins::official::seal(&copy));
        let refused = service.launch_spec(&listing, &manifest, &hash);
        assert!(
            refused.is_err(),
            "a rewritten official entry is never handed to the sandbox"
        );
        service.stop_all();
    }

    #[test]
    fn declining_or_cancelling_leaves_it_available() {
        let dir = tempfile::tempdir().unwrap();
        let archive = good_archive("kit");
        let (service, _env) = official_service(dir.path(), &archive);
        let rx = service.install_official("kit");
        let request = asked(&service);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            false
        ));
        assert_eq!(reply(rx), Err("Cancelled.".into()));
        assert_eq!(state_of(&service), OfficialPluginState::Available);
        assert_eq!(service.official_store().active_sha("kit"), None);

        let rx = service.install_official("kit");
        asked(&service);
        service.cancel_official_install("kit");
        assert_eq!(reply(rx), Err("Cancelled.".into()));
        assert!(PluginHost::consent(service.as_ref()).is_none());
        assert_eq!(state_of(&service), OfficialPluginState::Available);
        assert!(service.state.lock().candidates.is_empty());
        service.cancel_official_install("kit");
    }

    #[test]
    fn a_bad_download_or_a_pending_question_fails_with_the_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        let archive = good_archive("kit");
        let (service, _env) = official_service(dir.path(), &archive);
        std::fs::write(
            service.folders().data_dir.join("source/kit.tar.gz"),
            b"tampered",
        )
        .unwrap();
        assert_eq!(
            reply(service.install_official("kit")),
            Err("The download didn't match the copy this version of Ardia trusts, so it wasn't installed.".into())
        );
        std::fs::remove_file(service.folders().data_dir.join("source/kit.tar.gz")).unwrap();
        assert_eq!(
            reply(service.install_official("kit")),
            Err("Couldn't download it. Check your internet connection, then try again.".into())
        );
        assert_eq!(
            reply(service.install_official("nope")),
            Err("Not an official plugin.".into())
        );

        std::fs::write(
            service.folders().data_dir.join("source/kit.tar.gz"),
            &archive,
        )
        .unwrap();
        write_plugin(
            &service.folders().data_dir,
            "other",
            r#"{"manifest":2,"name":"other","title":"Other"}"#,
            &[],
        );
        service.rescan();
        assert!(service.request_consent("other", ConsentOwner::Window));
        assert_eq!(
            reply(service.install_official("kit")),
            Err(
                "Ardia is already asking about a plugin. Answer that first, then try again.".into()
            )
        );
        assert!(service.state.lock().installs.is_empty());
    }

    #[test]
    fn a_download_that_doesnt_match_counts_its_cause() {
        let _started = crate::telemetry::test_client::start_shared(true);
        let dir = tempfile::tempdir().unwrap();
        let archive = good_archive("kit");
        let (service, _env) = official_service(dir.path(), &archive);
        let source = std::fs::canonicalize(dir.path()).unwrap().join("source");
        std::fs::write(source.join("kit.tar.gz"), good_archive("kit2")).unwrap();
        let _ = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        assert!(reply(service.install_official("kit")).is_err());
        let counts = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        assert_eq!(counts.get("official_verify_failures"), Some(&json!(1)));
        assert_eq!(
            counts.get("official_fetch_cause_mismatch"),
            Some(&json!(1)),
            "{counts:?}"
        );
        let causes = counts
            .keys()
            .filter(|k| k.starts_with("official_fetch_cause_"))
            .count();
        assert_eq!(causes, 1, "{counts:?}");
        service.stop_all();
    }
}

mod official_updates_flow {
    use super::*;
    use crate::plugins::official::tests::{file, gz, manifest, pin_entry, sha, tar};
    use ardia_ui::plugins::model::ConsentVerb;

    fn archive(version: &str, extra: &str) -> Vec<u8> {
        let text = manifest("kit", version, extra);
        gz(&tar(&[file("kit/plugin.json", text.as_bytes())]))
    }

    fn installed_then_pinned(root: &Path, next: &[u8]) -> (Arc<PluginService>, String) {
        let data = std::fs::canonicalize(root).unwrap();
        let first = archive("1.0.0", "");
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let old_entry = pin_entry("kit", &first);
        std::fs::write(source.join(old_entry.file.as_deref().unwrap()), &first).unwrap();
        let folders = PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: vec![old_entry],
        };
        let service = PluginService::new(folders, Arc::new(FakeEnv::default()));
        service.set_official_source(Some(source.clone()));
        service.start();
        let rx = service.install_official("kit");
        wait_for(|| PluginHost::consent(service.as_ref()).is_some());
        let request = PluginHost::consent(service.as_ref()).unwrap();
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        drop(rx);
        service.stop_all();
        let mut new_entry = pin_entry("kit", next);
        new_entry.version = "1.1.0".into();
        new_entry.trusted = vec![sha(&first)];
        std::fs::write(source.join(new_entry.file.as_deref().unwrap()), next).unwrap();
        let folders = PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: vec![new_entry],
        };
        let updated = PluginService::new(folders, Arc::new(FakeEnv::default()));
        updated.set_official_source(Some(source));
        (updated, sha(next))
    }

    #[test]
    fn a_cosmetic_update_installs_by_itself_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", "");
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        wait_for(|| {
            service
                .settings_detail("kit")
                .is_some_and(|detail| detail.auto_update.is_some())
        });
        assert_eq!(
            service.official_store().active_sha("kit").as_deref(),
            Some(next_sha.as_str())
        );
        let record = read_records(&service.folders().data_dir)["kit"].clone();
        let updated = record.updated.expect("the update is noted");
        assert_eq!(updated.from.as_deref(), Some("1.0.0"));
        assert_eq!(updated.to.as_deref(), Some("1.1.0"));
        let detail = service.settings_detail("kit").unwrap();
        assert_eq!(
            detail.auto_update.map(|(title, _)| title).as_deref(),
            Some("Updated by itself to 1.1.0")
        );
        assert!(detail.active);
        assert_eq!(service.official_plugins()[0].update, None);
        service.stop_all();
    }

    #[test]
    fn an_update_that_needs_a_newer_ardia_never_switches() {
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","requires":"999.0.0""#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        let switched =
            || service.official_store().active_sha("kit").as_deref() == Some(next_sha.as_str());
        wait_for(|| {
            service
                .state
                .lock()
                .update_retries
                .fetch
                .contains_key("kit")
                || switched()
        });
        assert!(!switched());
        assert!(service.state.lock().candidates.is_empty());
        service.stop_all();
    }

    #[test]
    fn an_approved_update_that_cant_be_saved_keeps_the_old_copy_on() {
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","permissions":{"storage":true}"#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        wait_for(|| service.official_plugins()[0].update.is_some());
        let old_sha = service.official_store().active_sha("kit");
        let approved = read_records(&service.folders().data_dir)["kit"]
            .approved
            .clone();
        let rx = service.install_official("kit");
        wait_for(|| PluginHost::consent(service.as_ref()).is_some());
        let request = PluginHost::consent(service.as_ref()).unwrap();
        let blocker = service.folders().data_dir.join("plugins.json.saving");
        std::fs::create_dir(&blocker).unwrap();
        assert!(!PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        drop(rx);
        assert_eq!(service.official_store().active_sha("kit"), old_sha);
        assert_ne!(old_sha.as_deref(), Some(next_sha.as_str()));
        assert_eq!(
            read_records(&service.folders().data_dir)["kit"].approved,
            approved
        );
        assert!(service.settings_detail("kit").unwrap().active);
        std::fs::remove_dir(&blocker).unwrap();
        service.stop_all();
    }

    #[test]
    fn an_approved_update_that_cant_switch_yet_is_kept_and_retried() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","permissions":{"storage":true}"#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        wait_for(|| service.official_plugins()[0].update.is_some());
        let rx = service.install_official("kit");
        wait_for(|| PluginHost::consent(service.as_ref()).is_some());
        let request = PluginHost::consent(service.as_ref()).unwrap();
        let folder = service.official_store().plugin_folder("kit");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        let answered =
            PluginHost::answer_consent(service.as_ref(), ConsentOwner::Settings, request.id, true);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        drop(rx);
        assert!(!answered);
        assert_ne!(
            service.official_store().active_sha("kit").as_deref(),
            Some(next_sha.as_str())
        );
        assert!(service.state.lock().candidates.contains_key("kit"));
        assert!(
            service
                .state
                .lock()
                .update_retries
                .promote
                .contains_key("kit")
        );
        service.state.lock().update_retries.promote.clear();
        service.reconcile_official();
        wait_for(|| {
            service.official_store().active_sha("kit").as_deref() == Some(next_sha.as_str())
        });
        service.stop_all();
    }

    #[test]
    fn an_update_download_that_cant_be_unpacked_counts_its_cause() {
        let _started = crate::telemetry::test_client::start_shared(true);
        let dir = tempfile::tempdir().unwrap();
        let next = b"not a gzip file at all".to_vec();
        let (service, _) = installed_then_pinned(dir.path(), &next);
        let _ = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        service.start();
        wait_for(|| {
            service
                .state
                .lock()
                .update_retries
                .fetch
                .contains_key("kit")
        });
        let counts = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        assert_eq!(counts.get("official_verify_failures"), Some(&json!(1)));
        assert_eq!(
            counts.get("official_fetch_cause_unpack"),
            Some(&json!(1)),
            "{counts:?}"
        );
        service.stop_all();
    }

    #[test]
    fn an_approved_update_whose_copy_went_missing_is_fetched_again() {
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","permissions":{"storage":true}"#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        wait_for(|| service.official_plugins()[0].update.is_some());
        let rx = service.install_official("kit");
        wait_for(|| PluginHost::consent(service.as_ref()).is_some());
        let request = PluginHost::consent(service.as_ref()).unwrap();
        let copy = service.official_store().copy_path("kit", &next_sha);
        crate::plugins::official::discard(&copy);
        assert!(!copy.exists());
        let answered =
            PluginHost::answer_consent(service.as_ref(), ConsentOwner::Settings, request.id, true);
        drop(rx);
        assert!(!answered);
        assert!(!service.state.lock().candidates.contains_key("kit"));
        assert!(
            !service
                .state
                .lock()
                .update_retries
                .promote
                .contains_key("kit")
        );
        service.reconcile_official();
        wait_for(|| {
            service.official_store().active_sha("kit").as_deref() == Some(next_sha.as_str())
        });
        service.stop_all();
    }

    #[test]
    fn an_update_that_asks_for_more_waits_for_review() {
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","permissions":{"storage":true}"#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        service.start();
        wait_for(|| service.official_plugins()[0].update.is_some());
        let shown = service.official_plugins();
        assert_eq!(shown[0].update.as_deref(), Some("1.1.0"));
        assert_ne!(
            service.official_store().active_sha("kit").as_deref(),
            Some(next_sha.as_str())
        );
        let rx = service.install_official("kit");
        wait_for(|| PluginHost::consent(service.as_ref()).is_some());
        let request = PluginHost::consent(service.as_ref()).unwrap();
        assert_eq!(request.verb, ConsentVerb::Update);
        assert!(PluginHost::answer_consent(
            service.as_ref(),
            ConsentOwner::Settings,
            request.id,
            true
        ));
        drop(rx);
        wait_for_switch(&service, &next_sha);
        assert_eq!(service.official_plugins()[0].update, None);
        assert!(
            read_records(&service.folders().data_dir)["kit"]
                .updated
                .is_none()
        );
        service.stop_all();
    }

    fn wait_for_switch(service: &PluginService, sha: &str) {
        let expected = crate::plugins::official::folder_id(sha);
        wait_for(|| {
            let state = service.state.lock();
            state
                .listings
                .get("kit")
                .is_some_and(|listing| listing.folder_id == expected)
                && state.active("kit").is_some()
        });
    }

    fn approve_as_bundled(service: &PluginService, text: &str) -> String {
        let data = &service.folders().data_dir;
        let mut records = read_records(data);
        let bundled = crate::plugins::records::approval_hash(
            text,
            crate::plugins::folders::BUNDLED_FOLDER_ID,
        );
        let record = records.get_mut("kit").expect("kit's record");
        record.approved = Some(bundled.clone());
        record.previous = None;
        crate::plugins::records::write_records(data, &records).unwrap();
        bundled
    }

    fn migrations() -> u64 {
        ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref())
            .get("official_migrations_kept")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    #[test]
    fn an_approval_of_the_bundled_copy_keeps_an_update_that_asks_for_more() {
        let _started = crate::telemetry::test_client::start_shared(true);
        let dir = tempfile::tempdir().unwrap();
        let next = archive("1.1.0", r#","permissions":{"storage":true}"#);
        let (service, next_sha) = installed_then_pinned(dir.path(), &next);
        let bundled = approve_as_bundled(
            &service,
            &manifest("kit", "1.1.0", r#","permissions":{"storage":true}"#),
        );
        migrations();
        service.start();
        wait_for_switch(&service, &next_sha);
        assert!(
            PluginHost::consent(service.as_ref()).is_none(),
            "no review asked"
        );
        let record = read_records(&service.folders().data_dir)["kit"].clone();
        assert_eq!(
            record.approved,
            Some(crate::plugins::records::approval_hash(
                &manifest("kit", "1.1.0", r#","permissions":{"storage":true}"#),
                &crate::plugins::official::folder_id(&next_sha),
            ))
        );
        assert_eq!(record.previous, Some(bundled));
        assert_eq!(migrations(), 1);
        assert!(service.settings_detail("kit").unwrap().active);
        service.stop_all();
    }

    #[test]
    fn an_approval_of_the_bundled_copy_turns_the_same_installed_copy_on() {
        let _started = crate::telemetry::test_client::start(true);
        let dir = tempfile::tempdir().unwrap();
        let first = archive("1.0.0", "");
        let (service, _) = installed_then_pinned(dir.path(), &first);
        approve_as_bundled(&service, &manifest("kit", "1.0.0", ""));
        migrations();
        service.start();
        wait_for(|| service.settings_detail("kit").is_some_and(|d| d.active));
        assert_eq!(migrations(), 1);
        let other = approve_as_bundled(&service, &manifest("kit", "0.9.0", ""));
        service.stop_all();
        let again = PluginService::new(service.folders().clone(), Arc::new(FakeEnv::default()));
        migrations();
        again.start();
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !again.settings_detail("kit").unwrap().active,
            "another text's approval"
        );
        assert_eq!(
            read_records(&again.folders().data_dir)["kit"].approved,
            Some(other)
        );
        assert_eq!(migrations(), 0);
        again.stop_all();
    }
}

mod program_links {
    use super::*;
    use crate::plugins::official::tests::pin_entry;
    use crate::plugins::programs::{self, Places};
    use ardia_ui::plugins::model::ProgramsStatus;

    const TOOLS: &str = r#"{"manifest":2,"name":"tools","title":"Tools","version":"1.0.0",
    "contributes":{"programs":[{"name":"tool","path":"bin/tool"}]}}"#;

    fn linked_service(root: &Path, places: bool) -> (Arc<PluginService>, PathBuf) {
        let data = std::fs::canonicalize(root).unwrap();
        write_plugin(
            &data,
            "tools",
            TOOLS,
            &[("bin/tool", "#!/bin/sh\necho tool\n")],
        );
        let tool = data.join("config/plugins/tools/bin/tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cli = pin_entry("cli", b"x");
        cli.reserved_programs = vec!["ardia".into()];
        let folders = PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: vec![cli],
        };
        let service = PluginService::new(folders, Arc::new(FakeEnv::default()));
        if places {
            let mut found = Places::new(data.join("Programs"), data.join("bin"));
            found.shadowable = Vec::new();
            found.confined = Some(data.clone());
            service.set_program_places(Ok(found));
        }
        service.start();
        (service, data)
    }

    fn settled(service: &PluginService) -> Vec<ardia_ui::plugins::model::PluginPrograms> {
        wait_for(|| {
            let shown = PluginHost::plugin_programs(service);
            !shown.is_empty() && shown.iter().all(|p| p.status != ProgramsStatus::Linking)
        });
        PluginHost::plugin_programs(service)
    }

    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn turning_a_plugin_on_links_its_programs_and_off_takes_them_away() {
        let dir = tempfile::tempdir().unwrap();
        let (service, data) = linked_service(dir.path(), true);
        assert!(PluginHost::plugin_programs(service.as_ref()).is_empty());
        approve(&service, "tools");
        let shown = settled(&service);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].plugin, "tools");
        assert_eq!(shown[0].title, "Tools");
        assert_eq!(shown[0].programs, vec!["tool".to_owned()]);
        assert_eq!(
            shown[0].status,
            ProgramsStatus::Linked {
                linked: vec!["tool".into()],
                refused: Vec::new(),
                bin_dir: data.join("bin").display().to_string(),
            }
        );
        assert_eq!(shown[0].line(), "On your PATH: tool");
        assert!(!shown[0].can_relink());
        assert_eq!(
            service.linked_programs("tools"),
            vec![ardia_ui::host::LinkedProgram {
                program: "tool".into(),
                version: Some("1.0.0".into()),
            }]
        );
        assert!(service.linked_programs("nope").is_empty());
        assert!(programs::link_target(&data.join("bin/tool")).is_some());
        assert_eq!(
            PluginHost::relink_programs(service.as_ref(), "nope"),
            Err("This plugin has no programs.".into())
        );
        assert_eq!(
            PluginHost::relink_programs(service.as_ref(), "tools"),
            Ok(())
        );
        settled(&service);
        assert!(service.turn_plugin_off("tools"));
        assert!(PluginHost::plugin_programs(service.as_ref()).is_empty());
        assert!(service.linked_programs("tools").is_empty());
        wait_for(|| programs::link_target(&data.join("bin/tool")).is_none());
        assert!(service.remove_plugin_programs("tools"));
    }

    #[test]
    fn a_conflict_can_be_cleared_and_relinked() {
        let _started = crate::telemetry::test_client::start_shared(true);
        let dir = tempfile::tempdir().unwrap();
        let (service, data) = linked_service(dir.path(), true);
        std::fs::create_dir_all(data.join("bin")).unwrap();
        std::fs::write(data.join("bin/tool"), b"mine").unwrap();
        let _ = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        approve(&service, "tools");
        let shown = settled(&service);
        let counts = ardia_telemetry::counts::take(ardia_telemetry::consent_now().as_ref());
        assert_eq!(counts.get("program_link_cause_taken"), Some(&json!(1)));
        let reason = format!(
            "{} is someone else's; remove it to use this one",
            data.join("bin/tool").display()
        );
        assert_eq!(shown[0].line(), format!("tool: {reason}"));
        assert!(service.linked_programs("tools").is_empty());
        assert!(shown[0].can_relink());
        std::fs::remove_file(data.join("bin/tool")).unwrap();
        assert_eq!(
            PluginHost::relink_programs(service.as_ref(), "tools"),
            Ok(())
        );
        let shown = settled(&service);
        assert_eq!(shown[0].line(), "On your PATH: tool");
    }

    #[test]
    fn without_places_or_with_a_reserved_name_nothing_is_linked() {
        let dir = tempfile::tempdir().unwrap();
        let (service, data) = linked_service(dir.path(), false);
        approve(&service, "tools");
        let shown = settled(&service);
        assert_eq!(
            shown[0].line(),
            "Not on your PATH: this copy of Ardia doesn't put programs on PATH"
        );
        assert!(shown[0].can_relink());
        assert!(!data.join("bin").exists());
        assert!(!data.join("Programs").exists());

        let dir = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(dir.path()).unwrap();
        write_plugin(
            &data,
            "fake",
            r#"{"manifest":2,"name":"fake","title":"Fake","contributes":{"programs":[{"name":"ardia","path":"bin/ardia"}]}}"#,
            &[("bin/ardia", "#!/bin/sh\n")],
        );
        let mut cli = pin_entry("cli", b"x");
        cli.reserved_programs = vec!["ardia".into()];
        let service = PluginService::new(
            PluginFolders {
                data_dir: data.clone(),
                config_dir: data.join("config"),
                pin: vec![cli],
            },
            Arc::new(FakeEnv::default()),
        );
        let mut found = Places::new(data.join("Programs"), data.join("bin"));
        found.confined = Some(data.clone());
        service.set_program_places(Ok(found));
        service.start();
        approve(&service, "fake");
        let shown = settled(&service);
        assert_eq!(
            shown[0].line(),
            "Not on your PATH: ardia belongs to Ardia's official cli plugin"
        );
        assert!(!data.join("bin/ardia").exists());
    }
}

#[test]
fn install_phases_read_as_the_old_card() {
    use ardia_ui::host::OfficialInstallPhase;
    assert_eq!(
        OfficialInstallPhase::Downloading {
            received: 0,
            total: 0
        }
        .status()
        .as_deref(),
        Some("Downloading\u{2026}")
    );
    assert_eq!(
        OfficialInstallPhase::Downloading {
            received: 512,
            total: 2048
        }
        .status()
        .as_deref(),
        Some("Downloading\u{2026} 25%")
    );
    assert_eq!(
        OfficialInstallPhase::Downloading {
            received: 9,
            total: 4
        }
        .status()
        .as_deref(),
        Some("Downloading\u{2026} 100%")
    );
    assert_eq!(OfficialInstallPhase::Asking.status(), None);
    assert_eq!(
        OfficialInstallPhase::Installing.status().as_deref(),
        Some("Installing\u{2026}")
    );
}

#[test]
fn scratch_instances_never_touch_the_home_path() {
    use crate::plugins::programs;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let data = root.join("data");
    let home = root.join("home");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let home_bin = format!("cliBinDir={}", home.join(".local/bin").display());
    assert_eq!(
        programs::places_for(&data, true, Some(&home), Some(&home_bin))
            .err()
            .as_deref(),
        Some(programs::SCRATCH_OUTSIDE)
    );
    assert_eq!(
        programs::places_for(&data, true, Some(&home), None)
            .err()
            .as_deref(),
        Some(programs::SCRATCH_NEEDS_BIN)
    );
    let inside = format!("cliBinDir={}", data.join("bin").display());
    let mut places = programs::places_for(&data, true, Some(&home), Some(&inside)).unwrap();
    places.shadowable = Vec::new();
    write_plugin(
        &data,
        "tools",
        r#"{"manifest":2,"name":"tools","title":"Tools","contributes":{"programs":[{"name":"tool","path":"bin/tool"}]}}"#,
        &[("bin/tool", "#!/bin/sh\n")],
    );
    std::fs::set_permissions(
        data.join("config/plugins/tools/bin/tool"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let service = PluginService::new(
        PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: Vec::new(),
        },
        Arc::new(FakeEnv::default()),
    );
    service.set_program_places(Ok(places));
    service.start();
    assert!(service.request_consent("tools", ConsentOwner::Settings));
    let request = PluginHost::consent(service.as_ref()).unwrap();
    assert!(!request.lines.iter().any(|l| l.text == LOGIN_PATH_LINE));
    assert!(request.lines.iter().any(|l| l.text
        == format!(
            "Puts its programs in {}. Your shell's login file isn't changed",
            data.join("bin").display()
        )));
    assert!(PluginHost::answer_consent(
        service.as_ref(),
        ConsentOwner::Settings,
        request.id,
        true
    ));
    wait_for(|| programs::link_target(&data.join("bin/tool")).is_some());
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);

    let bare = PluginService::new(
        PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: Vec::new(),
        },
        Arc::new(FakeEnv::default()),
    );
    bare.start();
    assert!(bare.request_consent("tools", ConsentOwner::Settings));
    let request = PluginHost::consent(bare.as_ref()).unwrap();
    assert!(request.lines.iter().any(|l| l.text
        == "Its programs don't go on PATH here: this copy of Ardia doesn't put programs on PATH"));
}

const KNOBS: &str = r#"{"manifest":2,"name":"knobs","title":"Knobs","permissions":{"secrets":true},
"sidecar":{"run":["/bin/sh","h.sh"]},
"contributes":{"panels":[{"id":"page","mode":"tab","title":"Knobs Home","icon":"dial.low","file":"index.html"}],"settings":{"rows":[
 {"key":"loud","title":"Loud","type":"toggle","default":false},
 {"key":"side","title":"Side","type":"choice","default":"left","choices":[{"value":"left","title":"Left"},{"value":"right","title":"Right"}]},
 {"key":"count","title":"Count","type":"number","default":3,"min":1,"max":10,"step":1},
 {"key":"name","title":"Name","type":"text","default":"Ada"},
 {"key":"token","title":"Token","type":"secret","placeholder":"sk-…"}]},
 "commands":[{"name":"go","title":"Go","keywords":["run"],"when":"urlHost == 'example.com'","tool":"go"}],
 "tools":[{"name":"go","title":"Go"}]}}"#;

#[test]
fn settings_rows_validate_save_and_reach_the_running_plugin() {
    use ardia_ui::plugins::model::{SettingKind, SettingValue};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "knobs",
        KNOBS,
        &[
            (
                "h.sh",
                "while read -r l <&3; do echo \"$l\" >> \"$HOME/got.txt\"; done\n",
            ),
            ("index.html", "<p>hi</p>"),
        ],
    );
    let (service, env) = service(dir.path());
    service.start();
    assert!(PluginHost::setting_rows(service.as_ref(), "knobs").is_empty());
    approve(&service, "knobs");
    let rows = PluginHost::setting_rows(service.as_ref(), "knobs");
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, vec!["loud", "side", "count", "name", "token"]);
    assert_eq!(rows[2].value, SettingValue::Number(3.0));
    assert!(matches!(rows[4].kind, SettingKind::Secret { .. }));
    wait_for(|| {
        matches!(
            service.process_state("knobs"),
            Some(ProcessState::Running { .. })
        )
    });
    let set = |key: &str, value: SettingValue| {
        PluginHost::set_setting(service.as_ref(), "knobs", key, value)
    };
    assert!(set("side", SettingValue::Text("right".into())));
    assert!(set("count", SettingValue::Number(7.0)));
    assert!(set("loud", SettingValue::Bool(true)));
    for (key, hostile) in [
        ("side", SettingValue::Text("up".into())),
        ("side", SettingValue::Bool(true)),
        ("count", SettingValue::Number(11.0)),
        ("count", SettingValue::Number(f64::NAN)),
        ("count", SettingValue::Number(1e300)),
        ("loud", SettingValue::Text("yes".into())),
        ("name", SettingValue::Text("a\u{202e}b".into())),
        ("name", SettingValue::Text("x".repeat(100_000))),
        ("token", SettingValue::Text("leak".into())),
        ("nope", SettingValue::Bool(true)),
        ("__proto__", SettingValue::Bool(true)),
    ] {
        assert!(!set(key, hostile.clone()), "{key} took {hostile:?}");
    }
    assert!(!PluginHost::set_setting(
        service.as_ref(),
        "ghost",
        "loud",
        SettingValue::Bool(true)
    ));
    let saved = read_records(&service.folders().data_dir);
    assert_eq!(saved["knobs"].values["side"], json!("right"));
    assert_eq!(saved["knobs"].values["count"], json!(7));
    assert!(!saved["knobs"].values.contains_key("token"));
    let got = service
        .folders()
        .data_dir
        .join("PluginData/knobs/home/got.txt");
    wait_for(|| {
        std::fs::read_to_string(&got)
            .is_ok_and(|t| t.contains("plugin.values") && t.contains("\"loud\":true"))
    });
    let text = std::fs::read_to_string(&got).unwrap();
    assert!(!text.contains("token"), "{text}");
    assert!(!PluginHost::secret_row_is_set(
        service.as_ref(),
        "knobs",
        "token"
    ));
    assert!(PluginHost::set_secret_row(service.as_ref(), "knobs", "token", Some("s3")).is_ok());
    assert!(PluginHost::secret_row_is_set(
        service.as_ref(),
        "knobs",
        "token"
    ));
    assert!(PluginHost::set_secret_row(service.as_ref(), "knobs", "name", Some("s3")).is_err());
    assert!(PluginHost::set_secret_row(service.as_ref(), "knobs", "../x", Some("s3")).is_err());
    assert!(
        PluginHost::set_secret_row(
            service.as_ref(),
            "knobs",
            "token",
            Some(&"x".repeat(17 * 1024))
        )
        .is_err()
    );
    assert!(PluginHost::set_secret_row(service.as_ref(), "knobs", "token", None).is_ok());
    assert!(!PluginHost::secret_row_is_set(
        service.as_ref(),
        "knobs",
        "token"
    ));
    let actions = PluginHost::bar_actions(service.as_ref());
    let shown: Vec<(&str, &str)> = actions
        .iter()
        .map(|a| (a.action.as_str(), a.title.as_str()))
        .collect();
    assert_eq!(shown, vec![(":page", "Open Knobs Home"), ("go", "Go")]);
    assert_eq!(
        actions[1].keywords,
        vec!["run".to_owned(), "Knobs".to_owned()]
    );
    assert_eq!(actions[1].when.as_deref(), Some("urlHost == 'example.com'"));
    PluginHost::open_plugin_page(service.as_ref(), &WindowId::new("private"), "knobs");
    PluginHost::open_plugin_page(service.as_ref(), &WindowId::new("w1"), "knobs");
    assert_eq!(
        env.opened.lock().clone(),
        vec![(WindowId::new("w1"), "ardia://knobs".to_owned())]
    );
    service.stop_all();
}

#[test]
fn an_approved_plugin_turns_back_on_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "knobs",
        KNOBS,
        &[
            ("h.sh", "while read -r l <&3; do :; done\n"),
            ("index.html", ""),
        ],
    );
    let (service, _env) = service(dir.path());
    service.start();
    assert!(!PluginHost::turn_on_approved(service.as_ref(), "knobs"));
    approve(&service, "knobs");
    assert!(!PluginHost::turn_on_approved(service.as_ref(), "knobs"));
    assert!(service.turn_plugin_off("knobs"));
    assert!(PluginHost::setting_rows(service.as_ref(), "knobs").is_empty());
    assert!(PluginHost::turn_on_approved(service.as_ref(), "knobs"));
    assert_eq!(PluginHost::setting_rows(service.as_ref(), "knobs").len(), 5);
    assert!(read_records(&service.folders().data_dir)["knobs"].enabled);
    service.stop_all();
    write_plugin(
        dir.path(),
        "knobs",
        &KNOBS.replace("\"title\":\"Knobs\"", "\"title\":\"Knobs 2\""),
        &[
            ("h.sh", "while read -r l <&3; do :; done\n"),
            ("index.html", ""),
        ],
    );
    assert!(service.turn_plugin_off("knobs"));
    service.rescan();
    assert!(!PluginHost::turn_on_approved(service.as_ref(), "knobs"));
}

mod handed_page_contexts {
    use super::*;

    const PAGER: &str = r#"{"manifest":2,"name":"pager","title":"Pager","permissions":{"tabs":"read"},
"contributes":{"panels":[{"id":"default","mode":"tab","title":"Pager","icon":"doc","file":"index.html"}],
 "commands":[{"name":"open","title":"Open Pager","open":"tab","context":true}]}}"#;

    #[test]
    fn a_handed_tab_lives_only_while_the_page_and_approval_last() {
        let dir = tempfile::tempdir().unwrap();
        write_plugin(dir.path(), "pager", PAGER, &[("index.html", "<p>hi</p>")]);
        let (service, env) = service(dir.path());
        service.start();
        approve(&service, "pager");
        let page = TabId::new("page");
        env.urls.lock().insert(page.clone(), "ardia://pager".into());
        service.hand_context(
            &page,
            "pager",
            "ardia://pager",
            Some(super::super::page_contexts::PageContext {
                tab_id: TabId::new("source"),
                url: "https://example.com/a/b?secret=1".into(),
                title: "Example".into(),
            }),
        );
        let shown = service.shown_page_context(&page, "pager").expect("handed");
        let shown: Value = serde_json::from_str(&shown).unwrap();
        assert_eq!(shown["tabId"], "source");
        assert!(!shown["url"].as_str().unwrap().contains("secret"));
        assert!(service.shown_page_context(&page, "other").is_none());
        match PluginHost::page(service.as_ref(), &page, "pager") {
            Some(PluginPageState::File { context, .. }) => assert!(context.is_some()),
            other => panic!("{other:?}"),
        }
        env.urls
            .lock()
            .insert(page.clone(), "https://elsewhere.com".into());
        assert!(service.shown_page_context(&page, "pager").is_none());
        env.urls.lock().insert(page.clone(), "ardia://pager".into());
        assert!(service.shown_page_context(&page, "pager").is_none());
        service.hand_context(
            &page,
            "pager",
            "ardia://pager",
            Some(super::super::page_contexts::PageContext {
                tab_id: TabId::new("source"),
                url: "https://example.com".into(),
                title: "Example".into(),
            }),
        );
        assert!(service.turn_plugin_off("pager"));
        assert!(service.state.lock().page_contexts.is_empty());
        service.stop_all();
    }
}

fn fresh_state() -> Arc<ardia_state::BrowserState> {
    Arc::new(ardia_state::BrowserState::from_session(
        ardia_state::persistence::session::SessionData::fresh(
            ardia_state::persistence::session::LoadOptions::default(),
        ),
        1_795_000_000_000,
    ))
}

#[test]
fn a_state_flush_diffs_what_was_delivered_and_counts_under_the_most_restrictive_stamp() {
    let _started = crate::telemetry::test_client::start(true);
    let dir = tempfile::tempdir().unwrap();
    let (service, env) = service(dir.path());
    *env.browser.lock() = Some(fresh_state());
    service
        .state
        .lock()
        .subscriptions
        .insert(("watcher".into(), 1), Subscription::default());
    let sharing = crate::counted::token();
    assert!(sharing.is_some());
    let downloads = fresh_state();
    let rename = fresh_state();
    ardia_telemetry::counts::counting_under(sharing.clone(), || {
        service.state_delivered(downloads.clone())
    });
    ardia_telemetry::counts::counting_under(None, || service.state_delivered(rename.clone()));
    let (snapshot, counted_under) = service.take_flush();
    assert!(
        snapshot.is_some_and(|s| Arc::ptr_eq(&s, &rename)),
        "the flush diffs a state whose changes it has seen delivered"
    );
    assert_eq!(
        counted_under, None,
        "a diff mixing a change made while sharing was off must not count"
    );
    ardia_telemetry::counts::counting_under(sharing.clone(), || {
        service.state_delivered(downloads.clone())
    });
    ardia_telemetry::counts::counting_under(sharing.clone(), || {
        service.state_delivered(downloads.clone())
    });
    assert_eq!(service.take_flush().1, sharing);
    ardia_telemetry::counts::counting_under(None, || service.state_delivered(rename));
    ardia_telemetry::counts::counting_under(sharing, || service.state_delivered(downloads));
    assert_eq!(
        service.take_flush().1,
        None,
        "a later change can't lift a diff that also carries a change made while sharing was off"
    );
}

#[test]
fn a_plugin_page_tab_keeps_its_address_and_never_reaches_the_engine() {
    use ardia_engine::mock::MockCall;
    use ardia_engine::{BrowserEngine, EngineEvent, MockBrowserEngine, TabCommand};
    use ardia_state::ids::IdGen;
    use ardia_state::persistence::session::{LoadOptions, SessionData};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "pg",
        r#"{"manifest":2,"name":"pg","title":"Pg","contributes":{"panels":[{"id":"default","title":"Pg Page","icon":"doc","mode":"tab","file":"page/index.html"}]}}"#,
        &[("page/index.html", "<p>hi</p>")],
    );
    let store = Arc::new(ardia_state::BrowserStore::in_memory(
        ardia_state::BrowserState::from_session(
            SessionData::fresh(LoadOptions::default()),
            1_795_000_000_000,
        ),
        IdGen::with_launch("plugin-page-tab"),
    ));
    let mock = Arc::new(MockBrowserEngine::started());
    let engine: Arc<dyn BrowserEngine> = mock.clone();
    let app = crate::coordinator::AppCoordinator::new(
        store,
        engine,
        crate::coordinator::CoordinatorConfig::default(),
    );
    app.set_waker(|| {});
    app.start();
    let pump = || {
        for _ in 0..12 {
            if app.pump().rounds == 0 && app.poll_parked() == 0 {
                break;
            }
        }
    };
    pump();
    let data = std::fs::canonicalize(dir.path()).unwrap();
    let service = PluginService::new(
        PluginFolders {
            data_dir: data.clone(),
            config_dir: data.join("config"),
            pin: Vec::new(),
        },
        Arc::new(crate::plugins::CoordinatorEnv::new(app.weak())),
    );
    *app.plugins.lock() = Some(service.clone());
    service.set_isolated(true);
    service.start();
    approve(&service, "pg");
    let window = app.store().snapshot().window_order[0].clone();
    mock.take_calls();
    let tab = app
        .dispatch_action(ardia_state::Action::NewTab {
            window,
            tab: ardia_state::NewTab {
                url: Some("ardia://pg".into()),
                ..ardia_state::NewTab::default()
            },
        })
        .unwrap()
        .tab
        .unwrap();
    pump();
    let engine_tab = app.engine_tab(&tab).expect("the tab has an engine page");
    let loads: Vec<String> = mock
        .take_calls()
        .into_iter()
        .filter_map(|call| match call {
            MockCall::Tab(_, TabCommand::LoadUrl { url, .. }) => Some(url),
            _ => None,
        })
        .collect();
    assert!(
        !mock
            .tab_info(engine_tab)
            .unwrap()
            .url
            .starts_with("ardia://")
            && !loads.iter().any(|u| u.starts_with("ardia://")),
        "the engine was asked to load the plugin page: {:?} {loads:?}",
        mock.tab_info(engine_tab).unwrap().url
    );
    let shown = || {
        let state = app.store().snapshot();
        let listed = state.tab(tab.as_str()).unwrap();
        (
            listed.url.clone(),
            listed.title.clone(),
            listed.live.loading,
        )
    };
    assert_eq!(shown(), ("ardia://pg".into(), "Pg Page".into(), false));
    mock.set_page(engine_tab, "", false).unwrap();
    mock.emit(EngineEvent::UrlChanged {
        tab: engine_tab,
        url: String::new(),
    });
    mock.emit(EngineEvent::TitleChanged {
        tab: engine_tab,
        title: String::new(),
    });
    pump();
    assert_eq!(
        shown(),
        ("ardia://pg".into(), "Pg Page".into(), false),
        "the engine's blank page took the plugin page's address"
    );
    mock.set_page(engine_tab, "https://hidden.example/", true)
        .unwrap();
    app.resync();
    pump();
    assert_eq!(
        shown(),
        ("ardia://pg".into(), "Pg Page".into(), false),
        "a resync wrote the hidden engine page over the plugin page"
    );
    assert!(app.back_from_internal_page(&tab));
    assert!(app.reload_internal_page(&tab));
    assert!(PluginHost::is_plugin_page(service.as_ref(), "ardia://pg"));
    assert!(!PluginHost::is_plugin_page(
        service.as_ref(),
        "ardia://nobody"
    ));
    assert!(!PluginHost::is_plugin_page(
        service.as_ref(),
        "ardia://bookmarks"
    ));
}

#[test]
fn config_json_themes_from_files_and_plugins_become_the_base_palette() {
    let _base_theme_lock = crate::config_theme::isolated_base_theme();
    use ardia_theme::theme_file::base_roles;
    use ardia_theme::{RgbaColor, tokens};
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "dusk",
        r#"{"manifest":2,"name":"dusk","title":"Dusk","contributes":{"themes":[{"id":"dusk","title":"Dusk","file":"themes/dusk.json"}]}}"#,
        &[(
            "themes/dusk.json",
            r##"{"dark":{"toastFill":"#112233"},"light":{"toastFill":"#445566"}}"##,
        )],
    );
    let (service, _) = service(dir.path());
    service.start();
    approve(&service, "dusk");
    let config = std::fs::canonicalize(dir.path()).unwrap().join("config");
    let write = |name: &str, text: &str| {
        let path = config.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let shared = service.clone();
    let changes = Arc::new(Mutex::new(0));
    let counted = changes.clone();
    let theme = crate::config_theme::ConfigTheme::new(
        config.clone(),
        move || Some(shared.clone()),
        move || *counted.lock() += 1,
    );
    let toast = |dark: bool| base_roles(dark).toast_fill;

    write("config.json", r#"{"theme":"plugin:dusk/dusk"}"#);
    assert!(theme.reconcile());
    assert_eq!(toast(true), RgbaColor::rgba8(0x11, 0x22, 0x33, 1.0));
    assert_eq!(toast(false), RgbaColor::rgba8(0x44, 0x55, 0x66, 1.0));
    assert_eq!(base_roles(true).card, tokens::DARK.card);
    assert!(
        !theme.reconcile(),
        "reading the same files again changes nothing"
    );

    assert!(service.turn_plugin_off("dusk"));
    assert!(theme.plugins_changed());
    assert_eq!(toast(true), tokens::DARK.toast_fill);
    assert!(
        theme.problems()[0].contains("needs the dusk plugin turned on"),
        "{:?}",
        theme.problems()
    );

    write(
        "themes/nord.json",
        r##"{"light":{"toastFill":"rgb(1,2,3)"},"dark":{"bogus":"#fff"}}"##,
    );
    write("config.json", r#"{"theme":"nord"}"#);
    assert!(theme.reconcile());
    assert_eq!(toast(false), RgbaColor::rgba8(1, 2, 3, 1.0));
    assert_eq!(
        theme.problems(),
        vec!["themes/nord.json: dark.bogus isn't a colour role".to_owned()]
    );
    write("themes/nord.json", "{ not json");
    assert!(
        !theme.reconcile(),
        "a theme file that doesn't parse keeps its last good version"
    );
    assert_eq!(toast(false), RgbaColor::rgba8(1, 2, 3, 1.0));
    write("config.json", "{ also not json");
    assert!(
        !theme.reconcile(),
        "a config.json that doesn't parse keeps the theme showing"
    );
    assert_eq!(toast(false), RgbaColor::rgba8(1, 2, 3, 1.0));
    write("config.json", "[]");
    assert!(
        !theme.reconcile(),
        "a config.json that isn't an object keeps the theme showing"
    );
    assert_eq!(toast(false), RgbaColor::rgba8(1, 2, 3, 1.0));
    write("config.json", r#"{"theme":null}"#);
    assert!(theme.reconcile());
    assert_eq!(toast(false), tokens::LIGHT.toast_fill);
    assert_eq!(*changes.lock(), 4);
    let widths = Arc::new(Mutex::new(Vec::new()));
    let told = widths.clone();
    theme.on_sidebar_width(move |width| told.lock().push(width));
    write(
        "themes/look.json",
        r#"{"metrics":{"rowHeight":30,"sidebarWidth":240},"icons":{"plus":"plus.circle"},"type":{"bogus":1}}"#,
    );
    write("config.json", r#"{"theme":"look"}"#);
    assert!(theme.reconcile());
    let look = ardia_theme::theme_look::active_look().expect("the theme's look");
    assert_eq!(look.metrics.row_height, 30.0);
    assert_eq!(
        look.icons.get("plus").map(String::as_str),
        Some("plus.circle")
    );
    assert_eq!(*widths.lock(), vec![240.0]);
    assert_eq!(
        theme.problems(),
        vec![
            "themes/look.json: type.bogus isn't a type key (family, mono, scale, sizes, weights)"
                .to_owned()
        ]
    );
    write("config.json", r#"{"theme":null}"#);
    assert!(theme.reconcile());
    assert!(ardia_theme::theme_look::active_look().is_none());
    theme.stop();
    write("config.json", r#"{"theme":"nord"}"#);
    write(
        "themes/nord.json",
        r##"{"light":{"toastFill":"rgb(9,9,9)"}}"##,
    );
    assert!(!theme.reconcile(), "a stopped reader published a theme");
    assert_eq!(toast(false), tokens::LIGHT.toast_fill);
}

#[test]
fn a_plugin_theme_is_read_only_from_inside_its_approved_folder() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "sly",
        r#"{"manifest":2,"name":"sly","title":"Sly","contributes":{"themes":[{"id":"out","title":"Out","file":"themes/out.json"},{"id":"ok","title":"Ok","file":"themes/ok.json"}]}}"#,
        &[("themes/ok.json", r##"{"dark":{"accent":"#010203"}}"##)],
    );
    let outside = dir.path().join("secret.json");
    std::fs::write(&outside, r##"{"dark":{"accent":"#FFFFFF"}}"##).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        dir.path().join("config/plugins/sly/themes/out.json"),
    )
    .unwrap();
    let (service, _) = service(dir.path());
    service.start();
    approve(&service, "sly");
    assert!(service.theme_text("sly", "ok").is_ok());
    assert!(
        service.theme_text("sly", "out").is_err(),
        "a theme file linked out of the plugin was read"
    );
    assert!(service.theme_mark("sly", "ok").is_some());
    assert!(
        service.theme_mark("sly", "gone").is_none(),
        "a theme the plugin no longer offers still counts as on"
    );
}

#[test]
fn each_file_backed_tab_panel_opens_its_own_page() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "pp",
        r#"{"manifest":2,"name":"pp","title":"Pp","contributes":{"panels":[{"id":"default","mode":"tab","title":"Main","icon":"doc","file":"index.html"},{"id":"second","mode":"tab","title":"Second","icon":"doc","file":"b/two.html"}]}}"#,
        &[("index.html", "<p>one</p>"), ("b/two.html", "<p>two</p>")],
    );
    let (service, env) = service(dir.path());
    service.start();
    approve(&service, "pp");
    let tab = TabId::new("page");
    let url_for = |address: &str| {
        env.urls.lock().insert(tab.clone(), address.into());
        match PluginHost::page(service.as_ref(), &tab, "pp") {
            Some(PluginPageState::File { url, .. }) => url,
            other => panic!("{address}: {other:?}"),
        }
    };
    assert_eq!(url_for("ardia://pp"), "ardia-plugin://pp/index.html");
    assert_eq!(
        url_for("ardia://pp/notes/1"),
        "ardia-plugin://pp/index.html?ardiaPath=%2Fnotes%2F1"
    );
    assert_eq!(
        url_for("ardia://pp?ardiaPanel=second"),
        "ardia-plugin://pp/b/two.html?ardiaPath=%3FardiaPanel%3Dsecond"
    );
}

#[test]
fn a_symlinked_plugin_folder_is_watched_for_theme_edits() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("dotfiles/dusk");
    std::fs::create_dir_all(outside.join("themes")).unwrap();
    std::fs::write(
        outside.join("plugin.json"),
        r#"{"manifest":2,"name":"dusk","title":"Dusk","contributes":{"themes":[{"id":"dusk","title":"Dusk","file":"themes/dusk.json"}]}}"#,
    )
    .unwrap();
    std::fs::write(
        outside.join("themes/dusk.json"),
        r##"{"dark":{"accent":"#010203"}}"##,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("config/plugins")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.path().join("config/plugins/dusk")).unwrap();
    let (service, _) = service(dir.path());
    service.start();
    approve(&service, "dusk");
    let config = std::fs::canonicalize(dir.path()).unwrap().join("config");
    let theme = crate::config_theme::ConfigTheme::new(config, move || Some(service.clone()), || {});
    let watched = theme.watch_paths(&crate::config_theme::ThemeName::Plugin {
        plugin: "dusk".into(),
        id: "dusk".into(),
    });
    let real = std::fs::canonicalize(&outside).unwrap();
    assert!(
        watched.contains(&real.to_string_lossy().into_owned()),
        "{watched:?} misses the plugin's real folder {real:?}"
    );
}

#[test]
fn turning_a_plugin_on_and_off_never_waits_on_a_config_json_that_is_not_a_file() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "tint",
        r#"{"manifest":2,"name":"tint","title":"Tint","contributes":{"settings":{"defaults":{"readerFont":"serif"}}}}"#,
        &[],
    );
    let config = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("config/config.json");
    let fifo = std::ffi::CString::new(config.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let (service, _) = service(dir.path());
    service.start();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        approve(&service, "tint");
        let off = service.turn_plugin_off("tint");
        let _ = done.send(off);
    });
    assert_eq!(
        finished.recv_timeout(std::time::Duration::from_secs(5)),
        Ok(true),
        "turning the plugin on and off waited on the FIFO"
    );
    std::fs::remove_file(&config).unwrap();
    let mut big = String::from(r#"{"settings":{"readerFont":"serif"},"pad":""#);
    big.push_str(&"x".repeat(1 << 20));
    big.push_str("\"}");
    std::fs::write(&config, &big).unwrap();
    assert!(
        crate::plugins::defaults::file_keys(config.parent().unwrap()).is_empty(),
        "a config.json over 1 MB is read like one that can't be read"
    );
    std::fs::write(&config, r#"{"settings":{"readerFont":"serif"}}"#).unwrap();
    assert!(crate::plugins::defaults::file_keys(config.parent().unwrap()).contains("readerFont"));
}

#[test]
fn plugin_open_chains_after_anchor_across_multiple_urls() {
    let dir = tempfile::tempdir().unwrap();
    write_plugin(
        dir.path(),
        "opener",
        r#"{"manifest":2,"name":"opener","title":"Opener","permissions":{"commands":true}}"#,
        &[],
    );
    let (service, env) = service(dir.path());
    service.start();
    let manifest = {
        let state = service.state.lock();
        state.listings["opener"]
            .read
            .manifest
            .clone()
            .expect("manifest")
    };
    let params: Map<String, Value> = serde_json::from_value(json!({
        "urls": [
            "https://one.example/",
            "https://two.example/",
            "https://three.example/"
        ]
    }))
    .unwrap();
    let reply = service.open_tabs("opener", &manifest, &params);
    assert_eq!(reply.pointer("/result/ok"), Some(&Value::Bool(true)));
    let recorded = env.opened_after.lock().clone();
    assert_eq!(
        recorded,
        vec![
            (WindowId::new("w1"), "https://one.example/".into(), None),
            (
                WindowId::new("w1"),
                "https://two.example/".into(),
                Some(TabId::new("new-tab-1")),
            ),
            (
                WindowId::new("w1"),
                "https://three.example/".into(),
                Some(TabId::new("new-tab-2")),
            ),
        ]
    );
}
