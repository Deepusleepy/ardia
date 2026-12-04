import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const patchName = "chromium-fullscreen-ignores-own-capture.patch";
const wakeLockPatch = "chromium-capture-wake-lock-awake-only.patch";
const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, "../../..");
const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const layer = (file) => read(`../../../engine/chromium/src/chrome/browser/ardia/${file}`);
const core = (file) => read(`../../../engine/ardiacore/src/ardia/core/${file}`);
const patchUrl = new URL(`../../../engine/patches/${patchName}`, import.meta.url);
const patch = existsSync(patchUrl) ? readFileSync(patchUrl, "utf8") : "";
const series = read("../../../engine/patches/series")
  .split("\n")
  .map((line) => line.trim())
  .filter((line) => line && !line.startsWith("#"))
  .map((line) => {
    const [kind, name, platform = "all"] = line.split(/\s+/);
    return { kind, name, platform };
  });
const flat = (text) => text.replace(/\s+/g, " ").replace(/\( /g, "(");
const patchLines = patch.split("\n");
const added = patchLines
  .filter((line) => line.startsWith("+") && !line.startsWith("+++"))
  .map((line) => line.slice(1).trim());
const removed = patchLines
  .filter((line) => line.startsWith("-") && !line.startsWith("---"))
  .map((line) => line.slice(1).trim());
const addedText = added.join("\n").replace(/\s+/g, " ");

const requirePatch = () => {
  assert.ok(
    patch,
    `page full screen never leaves the tab while ardia browse holds it: ${patchName} is missing`,
  );
};

const extractPatchedBlock = (file, markerStart, markerEnd) => {
  const section = patch.split(`diff --git a/${file} b/${file}`)[1] ?? "";
  const nextDiff = section.indexOf("\ndiff --git ");
  const body = nextDiff >= 0 ? section.slice(0, nextDiff) : section;
  const kept = body
    .split("\n")
    .filter((line) => !line.startsWith("-") && !line.startsWith("+++") && !line.startsWith("@@"))
    .map((line) => (line.startsWith("+") || line.startsWith(" ") ? line.slice(1) : line))
    .join("\n");
  const start = kept.indexOf(markerStart);
  assert.ok(start >= 0, `missing ${markerStart} in ${file}`);
  const end = markerEnd ? kept.indexOf(markerEnd, start) : kept.length;
  assert.ok(end > start, `missing ${markerEnd} in ${file}`);
  return kept.slice(start, end);
};

test("the patch is applied right after the capturer-count patch, shared by every platform", () => {
  requirePatch();
  const at = series.findIndex((step) => step.kind === "chromium" && step.name === wakeLockPatch);
  assert.ok(at >= 0, `${wakeLockPatch} is not in the series`);
  assert.deepEqual(series[at + 1], { kind: "chromium", name: patchName, platform: "all" });
});

test("the patch edits the full screen controller and the web contents it asks", () => {
  requirePatch();
  for (const file of [
    "chrome/browser/ui/exclusive_access/fullscreen_controller.cc",
    "content/browser/web_contents/web_contents_impl.cc",
  ]) {
    assert.ok(patch.includes(`--- a/${file}`), `${patchName} does not edit ${file}`);
  }
});

test("full screen within a tab needs a visible capturer that is not one of Ardia's own holds or an active within-tab mode", () => {
  requirePatch();
  assert.ok(removed.includes("if (web_contents->IsBeingVisiblyCaptured()) {"));
  assert.ok(
    addedText.includes(
      "if (exclusive_access_tab() != web_contents && (content::ArdiaIsVisiblyCapturedByOthers(web_contents) || IsFullscreenWithinTab(web_contents))) {",
    ),
  );
  assert.ok(added.includes('#include "ardia/core/ac_content_hooks.h"  // nogncheck'));
});

test("a tab counts as captured by others when its visible capturers exceed Ardia's own holds", () => {
  requirePatch();
  assert.ok(
    addedText.includes("int (*g_ardia_own_visible_capture_count)(WebContents* contents) = nullptr;"),
  );
  assert.ok(addedText.includes("bool ArdiaIsVisiblyCapturedByOthers(WebContents* contents) {"));
  assert.ok(
    addedText.includes(
      "g_ardia_own_visible_capture_count ? g_ardia_own_visible_capture_count(contents) : 0",
    ),
  );
  assert.ok(addedText.includes("visible_capturer_count_ > g_ardia_own_visible_capture_offset;"));
  assert.ok(
    addedText.includes("base::AutoReset<int> offset(&g_ardia_own_visible_capture_offset, own);"),
  );
  assert.ok(
    !removed.some((line) => line.includes("IsBeingCaptured")),
    "real tab capture keeps Chrome's own checks",
  );
});

test("the patch holds no comments", () => {
  requirePatch();
  const comment = added.filter((line) => /^(\/\/|\/\*|\*|#(?!include ))/.test(line));
  assert.deepEqual(comment, []);
});

test("the hooks are declared for the engine layer and the patched content layer", () => {
  const hooks = core("ac_content_hooks.h").replace(/\s+/g, " ");
  assert.ok(
    hooks.includes("extern int (*g_ardia_own_visible_capture_count)(WebContents* contents);"),
  );
  assert.ok(hooks.includes("bool ArdiaIsVisiblyCapturedByOthers(WebContents* contents);"));
});

test("every Ardia hold that keeps a tab visible goes through KeepTabVisible, which updates counts around callbacks", () => {
  const header = layer("ac_cli_visible_tabs.h");
  assert.ok(header.includes("KeepTabVisible(content::WebContents* contents)"));
  const visible = flat(layer("ac_cli_visible_tabs.cc"));
  assert.ok(
    visible.includes("base::ScopedClosureRunner KeepTabVisible(content::WebContents* contents) {"),
  );
  assert.ok(
    visible.includes(
      "contents->IncrementCapturerCount(gfx::Size(), kStayHidden, kStayAwake, kIsActivity)",
    ),
  );
  assert.ok(
    visible.includes("content::g_ardia_own_visible_capture_count = &OwnVisibleCaptureCount;"),
  );
  assert.equal(
    visible.split("IncrementCapturerCount(").length - 1,
    1,
    "only the helper takes a visible count",
  );
  const addPos = visible.indexOf("OwnVisibleHolds::FromWebContents(contents)->Add();");
  const incPos = visible.indexOf("contents->IncrementCapturerCount(");
  assert.ok(addPos >= 0 && incPos > addPos, "KeepTabVisible increments OwnVisibleHolds before Chromium callbacks");
  const dropPos = visible.indexOf("holds->Drop();");
  const resetPos = visible.indexOf("capture.RunAndReset();");
  assert.ok(dropPos >= 0 && resetPos > dropPos, "DropOwnHold drops OwnVisibleHolds before Chromium callbacks");
  assert.ok(visible.includes("capture = KeepTabVisible(contents);"), "a DevTools client's hold is counted");

  const veto = core("ac_discard_veto.mm");
  assert.ok(veto.includes('#include "chrome/browser/ardia/ac_cli_visible_tabs.h"'));
  assert.ok(veto.includes("capture_ = ardia::KeepTabVisible(&GetWebContents());"), "the live hold is counted");
  assert.ok(!veto.includes("IncrementCapturerCount("));

  const sessions = flat(layer("ac_cli_devtools_sessions.cc"));
  assert.ok(
    sessions.includes("drawing_ = full_ ? KeepTabVisible(contents)"),
    "a full-scope session's hold is counted",
  );
  assert.ok(
    sessions.includes("contents->IncrementCapturerCount(gfx::Size(), true, false, false)"),
    "a read-only session stays hidden",
  );
});

test("the Windows engine accepts the shared patch and both engine docs have a row for it", () => {
  const accepted = read("../../../scripts/windows/engine/accepted-patches.txt").split("\n");
  assert.ok(accepted.includes(patchName), "scripts/windows/engine/accepted-patches.txt does not list it");
  const docs = read("../../../spec/engine/build.md");
  const row = docs.split("\n").find((line) => line.includes(`\`${patchName}\``)) ?? "";
  assert.ok(row, `spec/engine/build.md has no row for ${patchName}`);
  assert.ok(
    row.includes("KeepTabVisible") && /tab capture/.test(row),
    "the row does not say what stays as in Chrome",
  );
  const windows = read("../../../spec/engine/build-windows.md");
  assert.ok(
    windows.split("\n").some((line) => line.includes(`\`${patchName}\``) && line.includes("applies")),
    "spec/engine/build-windows.md has no row for it",
  );
});

test("compiled C++ behavior covers Ardia holds, real shares, callback ordering, and repeated fullscreen entry", () => {
  requirePatch();
  const webContentsPatch = extractPatchedBlock(
    "content/browser/web_contents/web_contents_impl.cc",
    "namespace {",
    "void WebContentsImpl::OnCapturerCountChanged()",
  );
  const enterFullscreenBranch = extractPatchedBlock(
    "chrome/browser/ui/exclusive_access/fullscreen_controller.cc",
    "if (enter_fullscreen) {",
    "",
  );

  const dir = mkdtempSync(join(tmpdir(), "ardia-fs-capture-"));
  try {
    const stub = (rel, content) => {
      const full = join(dir, "stubs", rel);
      mkdirSync(dirname(full), { recursive: true });
      writeFileSync(full, content);
    };

    stub("base/auto_reset.h", `#pragma once
namespace base {
template <typename T>
class AutoReset {
 public:
  AutoReset(T* target, T value) : target_(target), prev_(*target) { *target_ = value; }
  ~AutoReset() { *target_ = prev_; }
 private:
  T* target_;
  T prev_;
};
}
`);
    stub("base/functional/callback_forward.h", `#pragma once
#include <functional>
namespace base {
using OnceClosure = std::function<void()>;
using RepeatingClosure = std::function<void()>;
}
`);
    stub("base/functional/bind.h", `#pragma once
#include <functional>
#include <tuple>
#include <utility>
#include "base/functional/callback_forward.h"
namespace base {
template <typename Fn, typename... Args>
OnceClosure BindOnce(Fn fn, Args&&... args) {
  auto bound = std::make_shared<std::tuple<std::decay_t<Args>...>>(std::forward<Args>(args)...);
  return [fn, bound]() mutable {
    std::apply([&](auto&... unpacked) { fn(std::move(unpacked)...); }, *bound);
  };
}
}
`);
    stub("base/functional/callback_helpers.h", `#pragma once
#include <memory>
#include <utility>
#include "base/functional/callback_forward.h"
namespace base {
class ScopedClosureRunner {
 public:
  ScopedClosureRunner() = default;
  explicit ScopedClosureRunner(OnceClosure cb) : cb_(std::move(cb)) {}
  ScopedClosureRunner(ScopedClosureRunner&& o) noexcept : cb_(std::move(o.cb_)) { o.cb_ = nullptr; }
  ScopedClosureRunner& operator=(ScopedClosureRunner&& o) noexcept {
    if (this != &o) { RunAndReset(); cb_ = std::move(o.cb_); o.cb_ = nullptr; }
    return *this;
  }
  ScopedClosureRunner(const ScopedClosureRunner&) = delete;
  ScopedClosureRunner& operator=(const ScopedClosureRunner&) = delete;
  ~ScopedClosureRunner() { RunAndReset(); }
  explicit operator bool() const { return static_cast<bool>(cb_); }
  void RunAndReset() {
    if (cb_) { auto fn = std::move(cb_); cb_ = nullptr; fn(); }
  }
 private:
  OnceClosure cb_;
};
template <typename... Args>
OnceClosure DoNothingWithBoundArgs(Args&&... args) {
  auto held = std::make_shared<std::tuple<std::decay_t<Args>...>>(std::forward<Args>(args)...);
  return [held]() {};
}
}
`);
    stub("base/location.h", `#pragma once
#define FROM_HERE 0
`);
    stub("base/memory/weak_ptr.h", `#pragma once
#include <memory>
namespace base {
template <typename T>
class WeakPtr {
 public:
  WeakPtr() = default;
  WeakPtr(T* ptr, std::shared_ptr<bool> alive) : ptr_(ptr), alive_(std::move(alive)) {}
  T* get() const { return (alive_ && *alive_) ? ptr_ : nullptr; }
  explicit operator bool() const { return get() != nullptr; }
 private:
  T* ptr_ = nullptr;
  std::shared_ptr<bool> alive_;
};
}
`);
    stub("base/no_destructor.h", `#pragma once
#include <utility>
namespace base {
template <typename T>
class NoDestructor {
 public:
  template <typename... Args>
  explicit NoDestructor(Args&&... args) : value_(std::forward<Args>(args)...) {}
  T& operator*() { return value_; }
  T* operator->() { return &value_; }
 private:
  T value_;
};
}
`);
    stub("extensions/common/extension_id.h", `#pragma once
#include <string>
namespace extensions { using ExtensionId = std::string; }
`);
    stub("ui/gfx/geometry/size.h", `#pragma once
namespace gfx { class Size {}; }
`);
    stub("ardia/core/ac_launch_switches.h", `#pragma once
#include <string_view>
namespace ardiacore { inline bool TestFlag(std::string_view) { return false; } }
`);
    stub("chrome/browser/ardia/ac_cli_token_policy.h", `#pragma once
namespace content { class DevToolsAgentHostClient; }
namespace ardia { inline bool IsTokenClient(content::DevToolsAgentHostClient*) { return false; } }
`);
    stub("content/public/browser/browser_task_traits.h", `#pragma once
`);
    stub("content/public/browser/browser_thread.h", `#pragma once
#include "base/functional/callback_forward.h"
namespace content {
struct TaskRunner {
  void PostTask(int, base::OnceClosure cb) { if (cb) cb(); }
};
inline TaskRunner* GetUIThreadTaskRunner(int) {
  static TaskRunner runner;
  return &runner;
}
}
`);
    stub("content/public/browser/devtools_agent_host_client.h", `#pragma once
#include <string>
namespace content {
class DevToolsAgentHostClient {
 public:
  virtual ~DevToolsAgentHostClient() = default;
  virtual std::string GetTypeForMetrics() { return ""; }
};
}
`);
    stub("content/public/browser/devtools_agent_host.h", `#pragma once
#include <string>
namespace content {
class WebContents;
class DevToolsAgentHost {
 public:
  static constexpr const char* kTypePage = "page";
  static constexpr const char* kTypeFrame = "iframe";
  static constexpr const char* kTypeTab = "tab";
  virtual ~DevToolsAgentHost() = default;
  virtual std::string GetType() { return kTypePage; }
  virtual WebContents* GetWebContents() { return nullptr; }
};
}
`);
    stub("content/public/browser/web_contents_user_data.h", `#pragma once
#include <memory>
#include "content/public/browser/web_contents.h"
#define WEB_CONTENTS_USER_DATA_KEY_DECL() static const int kUserDataKey
#define WEB_CONTENTS_USER_DATA_KEY_IMPL(Type) const int Type::kUserDataKey = 0
namespace content {
template <typename T>
class WebContentsUserData : public WebContents::UserDataBase {
 public:
  explicit WebContentsUserData(WebContents&) {}
  static void CreateForWebContents(WebContents* wc) {
    if (wc && !FromWebContents(wc)) {
      wc->SetUserData(&T::kUserDataKey, std::unique_ptr<T>(new T(wc)));
    }
  }
  static T* FromWebContents(WebContents* wc) {
    return wc ? static_cast<T*>(wc->GetUserData(&T::kUserDataKey)) : nullptr;
  }
  static void RemoveForWebContents(WebContents* wc) {
    if (wc) wc->RemoveUserData(&T::kUserDataKey);
  }
};
}
`);
    stub("content/public/browser/web_contents.h", `#pragma once
#include <functional>
#include <memory>
#include <unordered_map>
#include "base/functional/callback_helpers.h"
#include "base/memory/weak_ptr.h"
#include "ui/gfx/geometry/size.h"
namespace content {
class WebContents {
 public:
  struct UserDataBase { virtual ~UserDataBase() = default; };
  virtual ~WebContents() { *alive_ = false; }
  virtual bool IsBeingDestroyed() const { return false; }
  virtual bool IsBeingVisiblyCaptured() = 0;
  virtual base::ScopedClosureRunner IncrementCapturerCount(
      const gfx::Size&, bool stay_hidden, bool stay_awake, bool is_activity) = 0;
  base::WeakPtr<WebContents> GetWeakPtr() { return base::WeakPtr<WebContents>(this, alive_); }
  void SetUserData(const void* key, std::unique_ptr<UserDataBase> data) {
    user_data_[key] = std::move(data);
  }
  UserDataBase* GetUserData(const void* key) const {
    auto it = user_data_.find(key);
    return it == user_data_.end() ? nullptr : it->second.get();
  }
  void RemoveUserData(const void* key) { user_data_.erase(key); }
 private:
  std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
  std::unordered_map<const void*, std::unique_ptr<UserDataBase>> user_data_;
};
}
`);

    const harness = `#include <algorithm>
#include <cassert>
#include <cstdio>
#include <functional>
#include <vector>

#include "ardia/core/ac_content_hooks.h"
#include "base/auto_reset.h"
#include "chrome/browser/ardia/ac_cli_visible_tabs.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_user_data.h"

void (*g_ardia_devtools_session_attached)(
    content::DevToolsAgentHostClient*, content::DevToolsAgentHost*, const void*) = nullptr;
void (*g_ardia_devtools_session_detached)(const void*) = nullptr;

namespace content {

class WebContentsImpl : public WebContents {
 public:
  bool IsBeingVisiblyCaptured() override;
  base::ScopedClosureRunner IncrementCapturerCount(
      const gfx::Size&, bool stay_hidden, bool, bool) override {
    if (stay_hidden) {
      ++hidden_capturer_count_;
    } else {
      ++visible_capturer_count_;
    }
    if (on_capturer_change_) on_capturer_change_(this);
    if (on_visibility_update_) on_visibility_update_(this);
    auto weak = GetWeakPtr();
    return base::ScopedClosureRunner([weak, stay_hidden]() {
      auto* self = static_cast<WebContentsImpl*>(weak.get());
      if (!self) {
        return;
      }
      if (stay_hidden) {
        --self->hidden_capturer_count_;
      } else {
        --self->visible_capturer_count_;
      }
      if (self->on_capturer_change_) self->on_capturer_change_(self);
      if (self->on_visibility_update_) self->on_visibility_update_(self);
    });
  }

  std::function<void(WebContents*)> on_capturer_change_;
  std::function<void(WebContents*)> on_visibility_update_;
  int visible_capturer_count_ = 0;
  int hidden_capturer_count_ = 0;
};

${webContentsPatch}

}

class FullscreenWithinTabHelper : public content::WebContentsUserData<FullscreenWithinTabHelper> {
 public:
  void SetIsFullscreenWithinTab(bool value) { active_ = value; }
  bool is_fullscreen_within_tab() const { return active_; }
 private:
  friend class content::WebContentsUserData<FullscreenWithinTabHelper>;
  explicit FullscreenWithinTabHelper(content::WebContents* wc)
      : content::WebContentsUserData<FullscreenWithinTabHelper>(*wc) {}
  bool active_ = false;
  WEB_CONTENTS_USER_DATA_KEY_DECL();
};
WEB_CONTENTS_USER_DATA_KEY_IMPL(FullscreenWithinTabHelper);

class FullscreenController {
 public:
  content::WebContents* exclusive_access_tab() const { return exclusive_access_tab_; }

  bool IsFullscreenWithinTab(content::WebContents* wc) const {
    auto* helper = wc ? FullscreenWithinTabHelper::FromWebContents(wc) : nullptr;
    if (helper && helper->is_fullscreen_within_tab()) {
      assert(exclusive_access_tab_ != wc);
      return true;
    }
    return false;
  }

  bool MaybeToggleFullscreenWithinTab(content::WebContents* web_contents, bool enter_fullscreen) {
${enterFullscreenBranch}
      return true;
    }
  } else {
    if (IsFullscreenWithinTab(web_contents)) {
      FullscreenWithinTabHelper::RemoveForWebContents(web_contents);
      return true;
    }
  }
  return false;
  }

  void EnterFullscreenModeForTab(content::WebContents* wc) {
    if (MaybeToggleFullscreenWithinTab(wc, true)) {
      return;
    }
    exclusive_access_tab_ = wc;
  }

  void ExitFullscreenModeForTab(content::WebContents* wc) {
    if (MaybeToggleFullscreenWithinTab(wc, false)) {
      return;
    }
    if (exclusive_access_tab_ == wc) {
      exclusive_access_tab_ = nullptr;
    }
  }

  content::WebContents* exclusive_access_tab_ = nullptr;
};

int main() {
  ardia::InstallCliVisibleTabs();

  assert(!content::ArdiaIsVisiblyCapturedByOthers(nullptr));
  assert(!ardia::KeepTabVisible(nullptr));

  content::WebContentsImpl wc;
  std::vector<bool> observed_others;
  wc.on_capturer_change_ = [&](content::WebContents* c) {
    observed_others.push_back(content::ArdiaIsVisiblyCapturedByOthers(c));
  };
  wc.on_visibility_update_ = [&](content::WebContents* c) {
    observed_others.push_back(content::ArdiaIsVisiblyCapturedByOthers(c));
  };

  auto hold1 = ardia::KeepTabVisible(&wc);
  assert(observed_others.size() == 2);
  assert(!observed_others[0] && !observed_others[1]);
  assert(wc.IsBeingVisiblyCaptured());
  assert(!content::ArdiaIsVisiblyCapturedByOthers(&wc));

  FullscreenController controller;
  controller.EnterFullscreenModeForTab(&wc);
  assert(controller.exclusive_access_tab_ == &wc);
  assert(!controller.IsFullscreenWithinTab(&wc));
  controller.ExitFullscreenModeForTab(&wc);
  assert(controller.exclusive_access_tab_ == nullptr);

  observed_others.clear();
  auto hold2 = ardia::KeepTabVisible(&wc);
  assert(observed_others.size() == 2 && !observed_others[0] && !observed_others[1]);
  observed_others.clear();
  hold2.RunAndReset();
  assert(observed_others.size() == 2 && !observed_others[0] && !observed_others[1]);
  assert(wc.IsBeingVisiblyCaptured());
  assert(!content::ArdiaIsVisiblyCapturedByOthers(&wc));

  observed_others.clear();
  auto external_share = wc.IncrementCapturerCount({}, false, true, true);
  assert(observed_others.size() == 2 && observed_others[0] && observed_others[1]);
  assert(content::ArdiaIsVisiblyCapturedByOthers(&wc));

  controller.EnterFullscreenModeForTab(&wc);
  assert(controller.IsFullscreenWithinTab(&wc));
  assert(controller.exclusive_access_tab_ == nullptr);

  external_share.RunAndReset();
  assert(wc.IsBeingVisiblyCaptured());
  assert(!content::ArdiaIsVisiblyCapturedByOthers(&wc));

  controller.EnterFullscreenModeForTab(&wc);
  assert(controller.IsFullscreenWithinTab(&wc));
  assert(controller.exclusive_access_tab_ == nullptr);

  controller.ExitFullscreenModeForTab(&wc);
  assert(!controller.IsFullscreenWithinTab(&wc));
  assert(controller.exclusive_access_tab_ == nullptr);

  controller.EnterFullscreenModeForTab(&wc);
  assert(controller.exclusive_access_tab_ == &wc);
  assert(!controller.IsFullscreenWithinTab(&wc));

  auto late_share = wc.IncrementCapturerCount({}, false, true, true);
  assert(content::ArdiaIsVisiblyCapturedByOthers(&wc));
  controller.EnterFullscreenModeForTab(&wc);
  assert(controller.exclusive_access_tab_ == &wc);
  assert(!controller.IsFullscreenWithinTab(&wc));
  controller.ExitFullscreenModeForTab(&wc);
  assert(controller.exclusive_access_tab_ == nullptr);
  assert(!controller.IsFullscreenWithinTab(&wc));
  late_share.RunAndReset();

  observed_others.clear();
  hold1.RunAndReset();
  assert(observed_others.size() == 2 && !observed_others[0] && !observed_others[1]);
  assert(!wc.IsBeingVisiblyCaptured());

  base::ScopedClosureRunner dangling;
  {
    content::WebContentsImpl doomed;
    dangling = ardia::KeepTabVisible(&doomed);
  }
  dangling.RunAndReset();

  std::printf("fullscreen own capture ok\\n");
  return 0;
}
`;

    const harnessPath = join(dir, "harness.cc");
    const binPath = join(dir, "harness");
    writeFileSync(harnessPath, harness);
    execFileSync(
      "c++",
      [
        "-std=c++20",
        "-Wall",
        "-Werror",
        `-I${join(dir, "stubs")}`,
        `-I${join(repoRoot, "engine/chromium/src")}`,
        `-I${join(repoRoot, "engine/ardiacore/src")}`,
        harnessPath,
        join(repoRoot, "engine/chromium/src/chrome/browser/ardia/ac_cli_visible_tabs.cc"),
        "-o",
        binPath,
      ],
      { stdio: "pipe" },
    );
    const out = execFileSync(binPath, { encoding: "utf8" });
    assert.match(out, /fullscreen own capture ok/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
