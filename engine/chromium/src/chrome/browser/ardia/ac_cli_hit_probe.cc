// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_hit_probe.h"
#include "chrome/browser/ardia/ac_cli_hit_probe_internal.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <map>
#include <optional>
#include <string>
#include <utility>
#include <vector>

#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "base/json/json_writer.h"
#include "base/location.h"
#include "base/memory/scoped_refptr.h"
#include "base/memory/weak_ptr.h"
#include "base/strings/strcat.h"
#include "base/task/sequenced_task_runner.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "content/public/browser/devtools_agent_host.h"
#include "content/public/browser/devtools_agent_host_client.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_observer.h"

namespace ardia {
namespace {

using namespace cli_hit_probe_internal;

using Outcome = base::expected<base::DictValue, std::string>;

constexpr base::TimeDelta kProbeDeadline = base::Seconds(3);
constexpr size_t kMaxAncestors = 32;
constexpr size_t kAncestorWaveSize = 4;
constexpr int kMaxProbesInFlight = 4;
constexpr int kMaxRescrolls = 3;
void Answer(PageSignalReply reply, Outcome outcome) {
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, base::BindOnce(std::move(reply), std::move(outcome)));
}

class HitProbe : public content::DevToolsAgentHostClient,
                 public content::WebContentsObserver {
 public:
  static base::ScopedClosureRunner Start(content::WebContents* contents,
                                         double x,
                                         double y,
                                         std::optional<int> target,
                                         PageSignalReply reply) {
    if (ProbeCounts().in_flight >= kMaxProbesInFlight) {
      Answer(std::move(reply),
             base::unexpected("ardia: too many hit tests are running"));
      return base::ScopedClosureRunner();
    }
    ++ProbeCounts().hit_tests;
    HitProbe* probe = new HitProbe(contents, x, y, target, std::move(reply));
    base::ScopedClosureRunner cancel(
        base::BindOnce(&HitProbe::Cancel, probe->weak_factory_.GetWeakPtr()));
    probe->Begin();
    return cancel;
  }

  void DispatchProtocolMessage(content::DevToolsAgentHost* agent_host,
                               base::span<const uint8_t> message) override {
    if (done_) {
      return;
    }
    std::optional<cli_hit_probe_internal::ProbeReply> reply =
        cli_hit_probe_internal::ParseProbeReply(base::as_string_view(message));
    auto it = reply ? steps_.find(reply->id) : steps_.end();
    if (it == steps_.end()) {
      return;
    }
    Step step = std::move(it->second);
    steps_.erase(it);
    if (reply->error) {
      return std::move(step.failed).Run(*reply->error);
    }
    std::move(step.done).Run(std::move(reply->result));
  }

  void AgentHostClosed(content::DevToolsAgentHost* agent_host) override {
    host_ = nullptr;
    Fail("ardia: the tab's target closed");
  }

  bool MayAttachToURL(const GURL& url, bool is_webui) override {
    return !is_webui;
  }
  bool IsTrusted() override { return false; }
  bool MayReadLocalFiles() override { return false; }
  bool MayWriteLocalFiles() override { return false; }

  void WebContentsDestroyed() override { Fail("ardia: the tab closed"); }

  void DidFinishNavigation(content::NavigationHandle* navigation) override {
    if (!navigation->HasCommitted() || navigation->IsSameDocument()) {
      return;
    }
    content::RenderFrameHost* frame = navigation->GetRenderFrameHost();
    if (navigation->IsInPrimaryMainFrame() ||
        (frame && !frame_id_.empty() &&
         frame->GetDevToolsFrameToken().ToString() == frame_id_)) {
      Fail("ardia: the page navigated during the hit test");
    }
  }

  void PrimaryMainFrameRenderProcessGone(
      base::TerminationStatus status) override {
    Fail("ardia: the page's process went away");
  }

  ~HitProbe() override {
    ReleaseSlot();
    if (host_) {
      scoped_refptr<content::DevToolsAgentHost> host = std::move(host_);
      host->DetachClient(this);
    }
  }

 private:
  using Next = base::OnceCallback<void(base::DictValue)>;
  using Failed = base::OnceCallback<void(const std::string&)>;

  struct Step {
    Next done;
    Failed failed;
  };

  enum class Phase { kDescribe, kResolve, kListeners };

  HitProbe(content::WebContents* contents,
           double x,
           double y,
           std::optional<int> target,
           PageSignalReply reply)
      : content::WebContentsObserver(contents),
        x_(x),
        y_(y),
        target_(target),
        reply_(std::move(reply)) {
    ++ProbeCounts().in_flight;
  }

  void ReleaseSlot() {
    if (slot_held_) {
      slot_held_ = false;
      --ProbeCounts().in_flight;
    }
  }

  void Cancel() {
    if (done_) {
      return;
    }
    ++ProbeCounts().cancelled;
    done_ = true;
    deadline_.Stop();
    steps_.clear();
    reply_.Reset();
    ReleaseSlot();
    base::SequencedTaskRunner::GetCurrentDefault()->DeleteSoon(FROM_HERE, this);
  }

  void Begin() {
    content::WebContents* contents = web_contents();
    if (!contents || contents->IsBeingDestroyed()) {
      return Fail("ardia: the tab closed");
    }
    host_ = content::DevToolsAgentHost::GetOrCreateFor(contents);
    if (!host_ || !host_->AttachClient(this)) {
      host_ = nullptr;
      return Fail("ardia: can't inspect this tab");
    }
    deadline_.Start(FROM_HERE, kProbeDeadline,
                    base::BindOnce(&HitProbe::Fail, base::Unretained(this),
                                   std::string("ardia: the page didn't answer "
                                               "in time")));
    Send("Page.getLayoutMetrics", base::DictValue(),
         base::BindOnce(&HitProbe::GotMetrics, weak_factory_.GetWeakPtr()));
  }

  void Send(const std::string& method, base::DictValue params, Next next) {
    Send(method, std::move(params), std::move(next),
         base::BindOnce(&HitProbe::StepFailed, weak_factory_.GetWeakPtr(),
                        method));
  }

  void Send(const std::string& method,
            base::DictValue params,
            Next next,
            Failed failed) {
    if (done_ || !host_) {
      return;
    }
    const int id = next_id_++;
    std::optional<std::string> json =
        base::WriteJson(CdpCommandEnvelope(id, method, std::move(params)));
    if (!json) {
      return Fail("ardia: couldn't write a command");
    }
    steps_[id] = Step{std::move(next), std::move(failed)};
    scoped_refptr<content::DevToolsAgentHost> host = host_;
    host->DispatchProtocolMessage(this, base::as_byte_span(*json));
  }

  void StepFailed(const std::string& method, const std::string& error) {
    Fail(FormatProbeStepError(method, error));
  }

  void GotMetrics(base::DictValue result) {
    const auto [page_x, page_y] = ScrollOf(result);
    scroll_ = {page_x, page_y};
    const double doc_x = std::round(page_x + x_);
    const double doc_y = std::round(page_y + y_);
    if (!HitCoordinateValid(doc_x, doc_y, kMaxHitCoordinate)) {
      return Fail("ardia: that point is outside the page");
    }
    Send("DOM.getNodeForLocation",
         LocationParams(static_cast<int>(doc_x), static_cast<int>(doc_y)),
         base::BindOnce(&HitProbe::GotHit, weak_factory_.GetWeakPtr()));
  }

  void GotHit(base::DictValue result) {
    std::optional<int> hit = result.FindInt("backendNodeId");
    const std::string* frame = result.FindString("frameId");
    if (!hit || !frame) {
      return Fail("ardia: nothing is drawn at that point");
    }
    hit_ = *hit;
    frame_id_ = *frame;
    Send("Page.getLayoutMetrics", base::DictValue(),
         base::BindOnce(&HitProbe::CheckedScroll, weak_factory_.GetWeakPtr()));
  }

  void CheckedScroll(base::DictValue result) {
    if (ScrollOf(result) != scroll_) {
      if (++rescrolls_ > kMaxRescrolls) {
        return Fail("ardia: the page kept scrolling during the hit test");
      }
      return GotMetrics(std::move(result));
    }
    content::RenderFrameHost* frame = FrameWithId(web_contents(), frame_id_);
    if (!frame || !cli_hit_probe_internal::FrameInspectable(frame)) {
      return Fail("ardia: DevTools can't inspect the frame at that point");
    }
    out_.Set(
        "hit",
        base::DictValue().Set("backendNodeId", hit_).Set("frameId", frame_id_));
    Send("DOM.describeNode", base::DictValue().Set("backendNodeId", hit_),
         base::BindOnce(&HitProbe::GotHitNode, weak_factory_.GetWeakPtr()));
  }

  void GotHitNode(base::DictValue result) {
    const base::DictValue* node = result.FindDict("node");
    const std::string* owned = node ? node->FindString("frameId") : nullptr;
    content::RenderFrameHost* child =
        owned ? FrameWithId(web_contents(), *owned) : nullptr;
    if (child && child->IsCrossProcessSubframe()) {
      MarkRemoteFrame(out_, *owned, target_ && *target_ == hit_);
      return End(std::move(out_));
    }
    Send("Page.createIsolatedWorld", WorldParams(frame_id_),
         base::BindOnce(&HitProbe::GotWorld, weak_factory_.GetWeakPtr()));
  }

  void GotWorld(base::DictValue result) {
    std::optional<int> context = result.FindInt("executionContextId");
    if (!context) {
      return Fail("ardia: couldn't reach the frame at that point");
    }
    world_ = *context;
    Send("DOM.resolveNode", ResolveBackendParams(hit_, world_),
         base::BindOnce(&HitProbe::GotHitObject, weak_factory_.GetWeakPtr()));
  }

  void GotHitObject(base::DictValue result) {
    const std::string* object = ObjectId(result);
    if (!object) {
      return Fail("ardia: the node at that point is gone");
    }
    hit_object_ = *object;
    if (!target_) {
      return WalkPath();
    }
    if (*target_ == hit_) {
      out_.Set("occluded", false);
      return WalkPath();
    }
    if (!cli_hit_probe_internal::ReachableFramesInspectable(web_contents())) {
      return Fail(
          "ardia: DevTools can't inspect every frame that node may be in");
    }
    Send("DOM.getDocument", base::DictValue().Set("depth", 0),
         base::BindOnce(&HitProbe::PushTarget, weak_factory_.GetWeakPtr()));
  }

  void PushTarget(base::DictValue result) {
    Send("DOM.pushNodesByBackendIdsToFrontend",
         base::DictValue().Set("backendNodeIds",
                               base::ListValue().Append(*target_)),
         base::BindOnce(&HitProbe::ResolveTarget, weak_factory_.GetWeakPtr()));
  }

  void ResolveTarget(base::DictValue result) {
    const base::ListValue* ids = result.FindList("nodeIds");
    if (!ids || ids->size() != 1 || !(*ids)[0].is_int() ||
        (*ids)[0].GetInt() <= 0) {
      return Fail("ardia: that backendNodeId isn't a node of this tab");
    }
    target_node_ = (*ids)[0].GetInt();
    Send("DOM.resolveNode", ResolveNodeParams(target_node_, world_),
         base::BindOnce(&HitProbe::GotTargetObject, weak_factory_.GetWeakPtr()),
         base::BindOnce(&HitProbe::TargetElsewhere,
                        weak_factory_.GetWeakPtr()));
  }

  void TargetElsewhere(const std::string& error) {
    Send("DOM.resolveNode", ResolveNodeParams(target_node_, 0),
         base::BindOnce(&HitProbe::TargetInOtherFrame,
                        weak_factory_.GetWeakPtr()),
         base::BindOnce(&HitProbe::TargetGone, weak_factory_.GetWeakPtr()));
  }

  void TargetInOtherFrame(base::DictValue result) {
    if (!ObjectId(result)) {
      return TargetGone(std::string());
    }
    MarkOccluded(true, false);
    WalkPath();
  }

  void TargetGone(const std::string& error) {
    Fail("ardia: there's no node with that backendNodeId");
  }

  void GotTargetObject(base::DictValue result) {
    const std::string* object = ObjectId(result);
    if (!object) {
      return TargetGone(std::string());
    }
    Send("Runtime.callFunctionOn", InsideCallParams(*object, hit_object_),
         base::BindOnce(&HitProbe::GotInside, weak_factory_.GetWeakPtr()));
  }

  void GotInside(base::DictValue result) {
    if (!ApplyInsideResult(result, out_)) {
      return Fail(
          "ardia: couldn't compare the node with the one at that point");
    }
    WalkPath();
  }

  void MarkOccluded(bool occluded, bool target_found) {
    MarkHitOccluded(out_, occluded, target_found);
  }

  void WalkPath() {
    Send("Runtime.callFunctionOn", PathCallParams(hit_object_),
         base::BindOnce(&HitProbe::GotPath, weak_factory_.GetWeakPtr()));
  }

  void GotPath(base::DictValue result) {
    const std::string* array = ObjectId(result);
    if (!array || result.FindDict("exceptionDetails")) {
      return Fail("ardia: couldn't read the nodes at that point");
    }
    Send("Runtime.getProperties",
         base::DictValue().Set("objectId", *array).Set("ownProperties", true),
         base::BindOnce(&HitProbe::GotAncestors, weak_factory_.GetWeakPtr()));
  }

  void GotAncestors(base::DictValue result) {
    ancestors_ = cli_hit_probe_internal::AncestorObjects(result, kMaxAncestors);
    if (ancestors_.empty()) {
      return Finish();
    }
    info_.clear();
    info_.resize(ancestors_.size());
    prefix_checked_ = 0;
    wave_end_ = 0;
    StartWave();
  }

  void StartWave() {
    wave_start_ = wave_end_;
    wave_end_ = std::min(wave_start_ + kAncestorWaveSize, info_.size());
    phase_waiting_ = 1;
    for (size_t i = wave_start_; i < wave_end_ && !done_; ++i) {
      ++phase_waiting_;
      Send("DOM.describeNode",
           base::DictValue().Set("objectId", ancestors_[i]),
           base::BindOnce(&HitProbe::GotAncestorNode,
                          weak_factory_.GetWeakPtr(), i),
           base::BindOnce(&HitProbe::AncestorFailed,
                          weak_factory_.GetWeakPtr(), i,
                          std::string("DOM.describeNode"), Phase::kDescribe));
    }
    PhaseStepDone(Phase::kDescribe);
  }

  void PhaseStepDone(Phase phase) {
    if (--phase_waiting_ != 0 || done_) {
      return;
    }
    switch (phase) {
      case Phase::kDescribe:
        return ResolveWave();
      case Phase::kResolve:
        return FetchWaveListeners();
      case Phase::kListeners:
        return FinishWave();
    }
  }

  void AncestorFailed(size_t index,
                      std::string method,
                      Phase phase,
                      const std::string& error) {
    if (done_) {
      return;
    }
    if (info_[index].error.empty()) {
      info_[index].error = FormatProbeStepError(method, error);
    }
    info_[index].finalized = true;
    if (phase == Phase::kListeners && TryAdvancePrefix()) {
      return;
    }
    PhaseStepDone(phase);
  }

  void GotAncestorNode(size_t index, base::DictValue result) {
    ParseAncestorNode(result, index, info_[index], out_);
    PhaseStepDone(Phase::kDescribe);
  }

  void ResolveWave() {
    phase_waiting_ = 1;
    for (size_t i = wave_start_; i < wave_end_ && !done_; ++i) {
      if (info_[i].finalized) {
        continue;
      }
      ++phase_waiting_;
      Send("DOM.resolveNode", ResolveBackendParams(info_[i].backend, 0),
           base::BindOnce(&HitProbe::GotMainWorldObject,
                          weak_factory_.GetWeakPtr(), i),
           base::BindOnce(&HitProbe::AncestorFailed,
                          weak_factory_.GetWeakPtr(), i,
                          std::string("DOM.resolveNode"), Phase::kResolve));
    }
    PhaseStepDone(Phase::kResolve);
  }

  void GotMainWorldObject(size_t index, base::DictValue result) {
    if (const std::string* object = ObjectId(result)) {
      info_[index].main_object = *object;
    } else {
      info_[index].finalized = true;
    }
    PhaseStepDone(Phase::kResolve);
  }

  void FetchWaveListeners() {
    if (TryAdvancePrefix()) {
      return;
    }
    phase_waiting_ = 1;
    for (size_t i = std::max(prefix_checked_, wave_start_);
         i < wave_end_ && !done_; ++i) {
      if (info_[i].finalized || info_[i].main_object.empty()) {
        info_[i].finalized = true;
        continue;
      }
      ++phase_waiting_;
      Send("DOMDebugger.getEventListeners",
           base::DictValue().Set("objectId", info_[i].main_object),
           base::BindOnce(&HitProbe::GotListeners, weak_factory_.GetWeakPtr(),
                          i),
           base::BindOnce(&HitProbe::AncestorFailed,
                          weak_factory_.GetWeakPtr(), i,
                          std::string("DOMDebugger.getEventListeners"),
                          Phase::kListeners));
    }
    PhaseStepDone(Phase::kListeners);
  }

  void GotListeners(size_t index, base::DictValue result) {
    if (done_) {
      return;
    }
    CollectClickTypes(result, info_[index].click_types);
    info_[index].finalized = true;
    if (TryAdvancePrefix()) {
      return;
    }
    PhaseStepDone(Phase::kListeners);
  }

  void FinishWave() {
    if (!TryAdvancePrefix()) {
      StartWave();
    }
  }

  bool TryAdvancePrefix() {
    std::string error;
    const PrefixOutcome step =
        AdvanceAncestorPrefix(info_, prefix_checked_, depth_, out_, error);
    if (step == PrefixOutcome::kFailed) {
      Fail(std::move(error));
      return true;
    }
    if (step == PrefixOutcome::kFinished) {
      Finish();
      return true;
    }
    return false;
  }

  void Finish() {
    if (done_) {
      return;
    }
    FinalizeHitProbeDict(out_, depth_, ancestors_.size());
    End(std::move(out_));
  }

  void Fail(std::string error) {
    if (done_) {
      return;
    }
    ++ProbeCounts().hit_tests_failed;
    End(base::unexpected(std::move(error)));
  }

  void End(Outcome outcome) {
    done_ = true;
    deadline_.Stop();
    steps_.clear();
    ReleaseSlot();
    if (reply_) {
      Answer(std::move(reply_), std::move(outcome));
    }
    base::SequencedTaskRunner::GetCurrentDefault()->DeleteSoon(FROM_HERE, this);
  }

  const double x_;
  const double y_;
  const std::optional<int> target_;
  PageSignalReply reply_;
  scoped_refptr<content::DevToolsAgentHost> host_;
  std::map<int, Step> steps_;
  int next_id_ = 1;
  bool done_ = false;
  bool slot_held_ = true;
  int target_node_ = 0;
  std::pair<double, double> scroll_;
  int rescrolls_ = 0;
  int hit_ = 0;
  std::string frame_id_;
  int world_ = 0;
  std::string hit_object_;
  std::vector<std::string> ancestors_;
  std::vector<AncestorInfo> info_;
  size_t phase_waiting_ = 0;
  size_t wave_start_ = 0;
  size_t wave_end_ = 0;
  size_t prefix_checked_ = 0;
  size_t depth_ = 0;
  base::DictValue out_;
  base::OneShotTimer deadline_;
  base::WeakPtrFactory<HitProbe> weak_factory_{this};
};

}

base::ScopedClosureRunner StartHitProbe(content::WebContents* contents,
                                        double x,
                                        double y,
                                        std::optional<int> target,
                                        PageSignalReply reply) {
  return HitProbe::Start(contents, x, y, target, std::move(reply));
}

}
