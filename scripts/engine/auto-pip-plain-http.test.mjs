import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const patch = readFileSync(
  fileURLToPath(new URL("../../engine/patches/chromium-auto-pip-global-switch.patch", import.meta.url)),
  "utf8",
);
const repoFile = (rel) => readFileSync(fileURLToPath(new URL(`../../${rel}`, import.meta.url)), "utf8");

const hunks = (() => {
  const files = patch.split(/^diff --git /m).filter(Boolean);
  assert.equal(files.length, 1, "the patch touches one file");
  assert.match(files[0], /^a\/chrome\/browser\/picture_in_picture\/auto_picture_in_picture_tab_helper\.cc /);
  return files[0]
    .split(/^(?=@@ )/m)
    .filter((part) => part.startsWith("@@ "))
    .map((part) => {
      const [header, ...rest] = part.replace(/\n$/, "").split("\n");
      const m = header.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/);
      assert.ok(m, `bad hunk header ${header}`);
      return {
        header,
        oldStart: Number(m[1]),
        oldCount: Number(m[2] ?? 1),
        newStart: Number(m[3]),
        newCount: Number(m[4] ?? 1),
        lines: rest,
      };
    });
})();

const lines = hunks.flatMap((h) => h.lines);
const added = lines.filter((l) => l.startsWith("+")).map((l) => l.slice(1));
const removed = lines.filter((l) => l.startsWith("-")).map((l) => l.slice(1));

test("the patch accepts plain-http pages in the eligibility scheme check", () => {
  assert.ok(
    removed.some((l) => /!url\.SchemeIs\(url::kHttpsScheme\) && !url\.SchemeIsFile\(\)/.test(l)),
    "the https-or-file-only test in IsEligibleForAutoPictureInPicture is replaced",
  );
  assert.ok(
    added.some((l) => /if \(!url\.SchemeIsHTTPOrHTTPS\(\) && !url\.SchemeIsFile\(\)\) \{/.test(l)),
    "http, https and file pages pass the scheme check",
  );
});

test("the scheme hunk sits in IsEligibleForAutoPictureInPicture and keeps its other checks", () => {
  const hunk = hunks.find((h) => h.lines.some((l) => /SchemeIsHTTPOrHTTPS/.test(l)));
  assert.ok(hunk, "a hunk changes the scheme check");
  const context = hunk.lines.filter((l) => l.startsWith(" ")).join("\n");
  assert.match(context, /const GURL url = web_contents\(\)->GetLastCommittedURL\(\);/);
  const body = hunk.lines.map((l) => l.slice(1)).join("\n");
  assert.match(body, /SchemeIsFile\(\)\) \{\n\s+return false;\n\s+\}/);
  assert.equal(removed.length, 2, `only the scheme comment and test leave: ${removed.join(" | ")}`);
});

test("the off switch stays: the content setting still blocks every scheme when the setting is off", () => {
  assert.ok(added.some((l) => /bool g_ardia_auto_picture_in_picture_off = false;/.test(l)));
  const at = added.findIndex((l) => /if \(g_ardia_auto_picture_in_picture_off\) \{/.test(l));
  assert.ok(at >= 0);
  assert.match(added[at + 1], /return CONTENT_SETTING_BLOCK;/);
});

test("hunk headers match their bodies and account for earlier additions", () => {
  let shift = 0;
  for (const h of hunks) {
    const oldCount = h.lines.filter((l) => !l.startsWith("+")).length;
    const newCount = h.lines.filter((l) => !l.startsWith("-")).length;
    assert.equal(h.oldCount, oldCount, `${h.header}: old line count`);
    assert.equal(h.newCount, newCount, `${h.header}: new line count`);
    assert.equal(h.newStart, h.oldStart + shift, `${h.header}: new start follows the earlier hunks`);
    shift += newCount - oldCount;
  }
  const starts = hunks.map((h) => h.oldStart);
  assert.deepEqual(starts, [...starts].sort((a, b) => a - b), "hunks are in file order");
});

test("the parity and engine docs say plain-http pages are eligible", () => {
  assert.match(repoFile("spec/engine/build.md"), /chromium-auto-pip-global-switch\.patch`[^\n]*plain http/);
  assert.match(repoFile("spec/dia-parity.md"), /Auto.PiP on tab switch[^\n]*plain[- ]http/);
});
