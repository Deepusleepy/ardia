// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_tab_probe_cache.h"

#include <set>
#include <utility>
#include <vector>

#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/location.h"
#include "base/memory/weak_ptr.h"
#include "base/no_destructor.h"
#include "base/task/sequenced_task_runner.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "chrome/browser/ardia/ac_cli_tab_ops.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_observer.h"
#include "content/public/browser/web_contents_user_data.h"

namespace ardia {
namespace {

constexpr base::TimeDelta kIdleProbeTtl = base::Seconds(15);
constexpr size_t kMaxWarmProbes = 8;

class TabProbeCache;

std::vector<TabProbeCache*>& WarmProbes() {
  static base::NoDestructor<std::vector<TabProbeCache*>> warm;
  return *warm;
}

bool ForgetSessionTree(TabProbeTargets& targets, const std::string& session) {
  bool changed = false;
  std::vector<std::string> pending = {session};
  while (!pending.empty()) {
    const std::string current = std::move(pending.back());
    pending.pop_back();
    for (const auto& [child, parent] : targets.parents) {
      if (parent == current) {
        pending.push_back(child);
      }
    }
    targets.parents.erase(current);
    changed |= std::erase_if(targets.children, [&](const auto& entry) {
                 return entry.second == current;
               }) > 0;
  }
  return changed;
}

class TabProbeCache : public content::WebContentsUserData<TabProbeCache>,
                      public content::WebContentsObserver {
 public:
  static LeasedProbe Take(content::WebContents* contents) {
    if (!contents || contents->IsBeingDestroyed()) {
      return {};
    }
    TabProbeCache* cache = FromWebContents(contents);
    if (!cache || !cache->probe_) {
      return {};
    }
    if (cache->drop_pending_ || !cache->probe_->attached() ||
        CliTabRefusal(contents) || CliAnyFrameRefused(contents) ||
        cache->probe_->TakeDroppedEvents() > 0) {
      cache->Drop();
      return {};
    }
    if (cache->pending_disables_ > 0) {
      return {};
    }
    cache->idle_timer_.Stop();
    cache->policy_.reset();
    cache->weak_factory_.InvalidateWeakPtrs();
    cache->Unlist();
    LeasedProbe leased;
    leased.probe = std::move(cache->probe_);
    leased.targets = std::exchange(cache->targets_, TabProbeTargets());
    leased.probe->SetEventSink(CdpEventSink());
    leased.probe->SetClosedCallback(base::OnceCallback<void(std::string)>());
    return leased;
  }

  static void Put(content::WebContents* contents,
                  std::unique_ptr<CdpSession> probe,
                  TabProbeTargets targets) {
    if (!contents || contents->IsBeingDestroyed() || !probe ||
        !probe->attached() || CliTabRefusal(contents) ||
        CliAnyFrameRefused(contents) || probe->TakeDroppedEvents() > 0) {
      return;
    }
    CreateForWebContents(contents);
    TabProbeCache* cache = FromWebContents(contents);
    if (!cache) {
      return;
    }
    cache->Store(std::move(probe), std::move(targets));
  }

  static void ReleaseAll() {
    std::vector<TabProbeCache*> caches = WarmProbes();
    for (TabProbeCache* cache : caches) {
      cache->Drop();
    }
  }

  ~TabProbeCache() override { Drop(); }

  void Drop() {
    drop_pending_ = false;
    pending_disables_ = 0;
    idle_timer_.Stop();
    policy_.reset();
    weak_factory_.InvalidateWeakPtrs();
    Unlist();
    targets_ = TabProbeTargets();
    std::unique_ptr<CdpSession> doomed = std::move(probe_);
    if (doomed) {
      doomed->SetEventSink(CdpEventSink());
      doomed->SetClosedCallback(base::OnceCallback<void(std::string)>());
    }
  }

  void WebContentsDestroyed() override { Drop(); }

  void PrimaryMainFrameRenderProcessGone(
      base::TerminationStatus status) override {
    Drop();
  }

  void DidFinishNavigation(content::NavigationHandle* navigation) override {
    if (navigation->HasCommitted() && !navigation->IsSameDocument() &&
        navigation->IsInPrimaryMainFrame()) {
      Drop();
    }
  }

 private:
  friend class content::WebContentsUserData<TabProbeCache>;

  explicit TabProbeCache(content::WebContents* contents)
      : content::WebContentsUserData<TabProbeCache>(*contents),
        content::WebContentsObserver(contents) {}

  void Unlist() { std::erase(WarmProbes(), this); }

  void Store(std::unique_ptr<CdpSession> probe, TabProbeTargets targets) {
    Drop();
    probe_ = std::move(probe);
    targets_ = std::move(targets);
    WarmProbes().push_back(this);
    while (WarmProbes().size() > kMaxWarmProbes) {
      WarmProbes().front()->Drop();
    }
    policy_ = std::make_unique<CliPolicyWatch>(
        web_contents(), base::BindRepeating(&TabProbeCache::PolicyChanged,
                                            weak_factory_.GetWeakPtr()));
    probe_->SetEventSink(base::BindRepeating(&TabProbeCache::IdleEvent,
                                             weak_factory_.GetWeakPtr()));
    probe_->SetClosedCallback(base::BindOnce(&TabProbeCache::IdleClosed,
                                             weak_factory_.GetWeakPtr()));
    idle_timer_.Start(
        FROM_HERE, kIdleProbeTtl,
        base::BindOnce(&TabProbeCache::Drop, weak_factory_.GetWeakPtr()));
    std::set<std::string> sessions = {std::string()};
    for (const auto& [target_id, session_id] : targets_.children) {
      if (!session_id.empty()) {
        sessions.insert(session_id);
      }
    }
    pending_disables_ += sessions.size();
    for (const std::string& session_id : sessions) {
      probe_->Send("Accessibility.disable", base::DictValue(),
                   base::BindOnce(&TabProbeCache::AccessibilityDisabled,
                                  weak_factory_.GetWeakPtr(), session_id),
                   session_id);
    }
  }

  void AccessibilityDisabled(std::string session_id, CdpResult result) {
    --pending_disables_;
    if (result.has_value() || !probe_) {
      return;
    }
    if (session_id.empty()) {
      return ScheduleDrop();
    }
    for (const auto& [target_id, active_session] : targets_.children) {
      if (active_session == session_id) {
        return ScheduleDrop();
      }
    }
  }

  void IdleEvent(const std::string& method,
                 base::DictValue params,
                 const std::string& session_id,
                 size_t bytes) {
    if (!probe_) {
      return;
    }
    HandleTabTargetEvent(probe_.get(), targets_, session_id, method, params);
  }

  void ScheduleDrop() {
    drop_pending_ = true;
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE,
        base::BindOnce(&TabProbeCache::Drop, weak_factory_.GetWeakPtr()));
  }

  void IdleClosed(std::string reason) { ScheduleDrop(); }

  void PolicyChanged() {
    if (CliTabRefusal(web_contents()) || CliAnyFrameRefused(web_contents())) {
      ScheduleDrop();
    }
  }

  std::unique_ptr<CdpSession> probe_;
  TabProbeTargets targets_;
  std::unique_ptr<CliPolicyWatch> policy_;
  base::OneShotTimer idle_timer_;
  bool drop_pending_ = false;
  size_t pending_disables_ = 0;
  base::WeakPtrFactory<TabProbeCache> weak_factory_{this};

  WEB_CONTENTS_USER_DATA_KEY_DECL();
};

WEB_CONTENTS_USER_DATA_KEY_IMPL(TabProbeCache);

}

base::DictValue TabProbeAutoAttachParams() {
  return base::DictValue()
      .Set("autoAttach", true)
      .Set("waitForDebuggerOnStart", false)
      .Set("flatten", true);
}

bool HandleTabTargetEvent(CdpSession* probe,
                          TabProbeTargets& targets,
                          const std::string& event_session_id,
                          const std::string& method,
                          const base::DictValue& params) {
  if (method == "Target.attachedToTarget") {
    const std::string* child = params.FindString("sessionId");
    const base::DictValue* info = params.FindDict("targetInfo");
    const std::string* target = info ? info->FindString("targetId") : nullptr;
    const std::string* type = info ? info->FindString("type") : nullptr;
    if (child && target && type && *type == "iframe") {
      targets.children[*target] = *child;
      targets.parents[*child] = event_session_id;
      if (probe && probe->attached()) {
        probe->Send("Target.setAutoAttach", TabProbeAutoAttachParams(),
                    base::DoNothingAs<void(CdpResult)>(), *child);
      }
      return true;
    }
    return false;
  }
  if (method == "Target.detachedFromTarget") {
    const std::string* child = params.FindString("sessionId");
    return child && ForgetSessionTree(targets, *child);
  }
  return false;
}

LeasedProbe TakePooledTabProbe(content::WebContents* contents) {
  return TabProbeCache::Take(contents);
}

void PutPooledTabProbe(content::WebContents* contents,
                       std::unique_ptr<CdpSession> probe,
                       TabProbeTargets targets) {
  TabProbeCache::Put(contents, std::move(probe), std::move(targets));
}

void ReleaseAllPooledTabProbes() {
  TabProbeCache::ReleaseAll();
}

}
