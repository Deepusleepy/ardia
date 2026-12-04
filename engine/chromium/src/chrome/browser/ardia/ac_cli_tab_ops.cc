// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_tab_ops_internal.h"

#include <memory>
#include <optional>
#include <string>
#include <utility>

#include "base/functional/bind.h"
#include "base/location.h"
#include "base/task/sequenced_task_runner.h"
#include "content/public/browser/host_zoom_map.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/render_widget_host_view.h"
#include "content/public/browser/web_contents.h"
#include "third_party/blink/public/common/page/page_zoom.h"
#include "ui/gfx/geometry/size.h"

namespace ardia {

void TabOp::Start(content::WebContents* contents, TabOpArgs args, Reply out) {
  (new TabOp(contents, std::move(args), std::move(out)))->Begin();
}

void TabOp::WebContentsDestroyed() {
  Fail("the tab closed");
}

void TabOp::PrimaryMainFrameRenderProcessGone(base::TerminationStatus status) {
  Fail("the page's process went away");
}

void TabOp::DidFinishNavigation(content::NavigationHandle* navigation) {
  if (navigation->HasCommitted() && !navigation->IsSameDocument()) {
    any_document_changed_ = true;
    if (!pressing_ && navigation->IsInPrimaryMainFrame()) {
      Fail("the page navigated before Ardia finished reading it");
    }
  }
}

TabOp::~TabOp() {
  if (op_id_) {
    FinishCliOp(op_id_);
  }
}

TabOp::TabOp(content::WebContents* contents, TabOpArgs args, Reply out)
    : content::WebContentsObserver(contents),
      args_(std::move(args)),
      out_(std::move(out)) {}

void TabOp::Begin() {
  content::WebContents* contents = web_contents();
  if (std::optional<std::string> refused = CliTabRefusal(contents)) {
    return Fail(*refused);
  }
  switch (args_.kind) {
    case TabOpKind::kSnapshot:
      ++CliCounts().snapshots;
      break;
    case TabOpKind::kHitTest:
      ++CliCounts().hit_tests;
      break;
    case TabOpKind::kClick:
      ++CliCounts().clicks;
      break;
  }
  if (!args_.owner.empty()) {
    op_id_ = RegisterCliOp(
        args_.owner,
        base::BindOnce(&TabOp::Fail, weak_factory_.GetWeakPtr(),
                       std::string("cancelled")));
  }
  policy_ = std::make_unique<CliPolicyWatch>(
      contents,
      base::BindRepeating(&TabOp::PolicyChanged, weak_factory_.GetWeakPtr()));
  if (args_.kind == TabOpKind::kClick) {
    drawing_ = contents->IncrementCapturerCount(gfx::Size(), true, false,
                                                false);
  }
  deadline_.Start(FROM_HERE, kOpDeadline,
                  base::BindOnce(&TabOp::Fail, base::Unretained(this),
                                 std::string("the page didn't answer in "
                                             "time")));
  TakeTree();
}

void TabOp::TakeTree() {
  content::WebContents* contents = web_contents();
  if (!contents || contents->IsBeingDestroyed()) {
    return Fail("the tab closed");
  }
  if (std::optional<std::string> refused = CliTabRefusal(contents)) {
    return Fail(*refused);
  }
  any_document_changed_ = false;
  structure_changed_ = false;
  content::RenderWidgetHostView* view = contents->GetRenderWidgetHostView();
  const double dsf = view ? view->GetDeviceScaleFactor() : 1.0;
  const double zoom = blink::ZoomLevelToZoomFactor(
      content::HostZoomMap::GetZoomLevel(contents));
  scale_ = dsf * zoom;
  if (!probe_) {
    LeasedProbe leased = TakePooledTabProbe(contents);
    if (leased.probe) {
      ++CliCounts().probes_reused;
      auto_attach_ok_ = true;
      probe_ = std::move(leased.probe);
      targets_ = std::move(leased.targets);
      probe_->SetEventSink(
          base::BindRepeating(&TabOp::ProbeEvent, weak_factory_.GetWeakPtr()));
    } else {
      ++CliCounts().probes_missed;
      return AttachProbe();
    }
  }
  reader_ = std::make_unique<PageReader>(contents, probe_.get(),
                                         &targets_.children, scale_);
  reader_->Read(base::BindOnce(&TabOp::GotModel, weak_factory_.GetWeakPtr()));
}

void TabOp::GotModel(base::expected<PageModel, std::string> model) {
  if (!model.has_value()) {
    if (empty_trees_ < kMaxEmptyTrees) {
      ++empty_trees_;
      return RetakeAfterDelay();
    }
    return Fail(model.error());
  }
  if (std::optional<std::string> refused = CliTabRefusal(web_contents())) {
    return Fail(*refused);
  }
  model_ = std::move(model.value());
  hits_.Use(probe_.get(), &*model_);
  hits_.ForgetScroll();
  if (args_.kind != TabOpKind::kClick) {
    hits_.SeedScroll(std::string(), model_->main_scroll);
  }
  if (rechecking_) {
    return Recheck();
  }
  Proceed();
}

void TabOp::AttachProbe() {
  std::string error;
  probe_ = CdpSession::Attach(web_contents(), CdpAccess{}, &error);
  if (!probe_) {
    return Fail(error);
  }
  probe_->SetEventSink(
      base::BindRepeating(&TabOp::ProbeEvent, weak_factory_.GetWeakPtr()));
  probe_->Send("Target.setAutoAttach", TabProbeAutoAttachParams(),
               base::BindOnce(&TabOp::AutoAttached,
                              weak_factory_.GetWeakPtr()));
}

void TabOp::ProbeEvent(const std::string& method,
                       base::DictValue params,
                       const std::string& session_id,
                       size_t bytes) {
  if (HandleTabTargetEvent(probe_.get(), targets_, session_id, method,
                           params)) {
    structure_changed_ = true;
    if (reader_ && method == "Target.attachedToTarget") {
      reader_->NotifySessionAttached();
    }
  }
}

void TabOp::PolicyChanged() {
  if (std::optional<std::string> refused = CliTabRefusal(web_contents())) {
    return Fail(*refused);
  }
  if (ModelFrameRefused()) {
    Fail("a frame in this tab can't be used");
  }
}

void TabOp::AutoAttached(CdpResult result) {
  auto_attach_ok_ = result.has_value();
  TakeTree();
}

void TabOp::Proceed() {
  switch (args_.kind) {
    case TabOpKind::kSnapshot:
      return StartOcclusion();
    case TabOpKind::kHitTest:
    case TabOpKind::kClick:
      return LocateTarget();
  }
}

int TabOp::ScopeRoot() const {
  return model_->modal >= 0 && !args_.whole_page ? model_->modal : 0;
}

void TabOp::StartOcclusion() {
  if (!args_.occlusion || !probe_) {
    return FinishSnapshot();
  }
  checks_ = OcclusionCandidates(*model_, ScopeRoot(), kMaxOcclusionChecks);
  if (checks_.empty()) {
    return FinishSnapshot();
  }
  remaining_occlusion_ = checks_.size();
  for (int item : checks_) {
    if (finished_) {
      return;
    }
    HitAt(model_->ClickPoint(item),
          base::BindOnce(&TabOp::OcclusionHit, weak_factory_.GetWeakPtr(),
                         item));
  }
}

void TabOp::OcclusionHit(int item, int hit) {
  if (finished_) {
    return;
  }
  const int blocker = BlockerOf(*model_, hit, item);
  if (blocker >= 0) {
    occluded_by_[item] = blocker;
    ++CliCounts().occluded_refs;
  }
  if (--remaining_occlusion_ == 0) {
    FinishSnapshot();
  }
}

void TabOp::HitAt(gfx::PointF point, HitDone done) {
  hits_.Use(probe_.get(), &*model_);
  hits_.HitAt(point, std::move(done));
}

bool TabOp::ModelFrameRefused() {
  return model_ && ModelFramesRefused(web_contents(), *model_);
}

void TabOp::FinishSnapshot() {
  if (ModelFrameRefused()) {
    return Fail("a frame in this tab can't be read");
  }
  RefStore::CreateForWebContents(web_contents());
  SnapshotRender render;
  render.scope = ScopeRoot();
  render.max_refs = args_.max_refs;
  render.max_text = args_.max_text;
  render.interactive_only = args_.interactive_only;
  render.occlusion = args_.occlusion;
  render.occlusion_unavailable = occlusion_unavailable_;
  render.checks = checks_.size();
  Finish(RenderSnapshot(*model_, RefStore::FromWebContents(web_contents()),
                        occluded_by_, render));
}

void TabOp::Fail(const std::string& why) {
  if (args_.kind == TabOpKind::kSnapshot) {
    ++CliCounts().snapshots_failed;
  }
  Finish(base::unexpected(why));
}

void TabOp::Finish(Outcome outcome) {
  if (finished_) {
    return;
  }
  finished_ = true;
  waiting_frame_ = false;
  waiting_scroll_frame_ = false;
  waiting_quick_frame_ = false;
  deadline_.Stop();
  frame_timer_.Stop();
  scroll_timer_.Stop();
  quick_timer_.Stop();
  drawing_.RunAndReset();
  weak_factory_.InvalidateWeakPtrs();
  hits_.Use(nullptr, nullptr);
  reader_.reset();
  content::WebContents* contents = web_contents();
  if (outcome.has_value() && auto_attach_ok_ && probe_ && probe_->attached() &&
      !any_document_changed_ && contents && !contents->IsBeingDestroyed() &&
      !CliTabRefusal(contents) && !CliAnyFrameRefused(contents) &&
      !ModelFrameRefused()) {
    PutPooledTabProbe(contents, std::move(probe_), std::move(targets_));
  } else {
    probe_.reset();
  }
  Observe(nullptr);
  if (outcome.has_value()) {
    out_.Send(std::move(outcome.value()));
  } else {
    out_.Error(outcome.error());
  }
  base::SequencedTaskRunner::GetCurrentDefault()->DeleteSoon(FROM_HERE, this);
}

void StartTabOp(content::WebContents* contents, TabOpArgs args, Reply out) {
  TabOp::Start(contents, std::move(args), std::move(out));
}

}
