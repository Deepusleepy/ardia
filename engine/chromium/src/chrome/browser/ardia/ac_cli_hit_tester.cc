// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_hit_tester.h"

#include <cmath>
#include <optional>
#include <utility>

#include "base/functional/bind.h"

namespace ardia {
namespace {

constexpr int kMaxHitDepth = 24;

}

FrameHitTester::FrameHitTester() = default;

FrameHitTester::~FrameHitTester() = default;

void FrameHitTester::Use(CdpSession* probe, const PageModel* model) {
  const bool changed = probe_ != probe || model_ != model;
  probe_ = probe;
  model_ = model;
  if (changed) {
    ForgetScroll();
  }
}

void FrameHitTester::ForgetScroll() {
  ++generation_;
  scrolls_.clear();
  auto dropped = std::move(pending_metrics_);
  pending_metrics_.clear();
  for (auto& [session, waiters] : dropped) {
    for (PendingHit& waiter : waiters) {
      std::move(waiter.done).Run(-1);
    }
  }
}

void FrameHitTester::SeedScroll(const std::string& session,
                                gfx::Vector2dF scroll) {
  scrolls_[session] = scroll;
}

void FrameHitTester::HitAt(gfx::PointF global, HitDone done) {
  if (!probe_ || !model_) {
    return std::move(done).Run(-1);
  }
  HitIn(0, global, 0, std::move(done));
}

void FrameHitTester::HitIn(int frame, gfx::PointF global, int depth, HitDone done) {
  const std::string session = model_->frames[frame].session;
  auto scroll = scrolls_.find(session);
  if (scroll != scrolls_.end()) {
    return Locate(frame, global, depth, scroll->second, std::move(done));
  }
  auto& waiters = pending_metrics_[session];
  const bool first = waiters.empty();
  waiters.push_back({frame, global, depth, std::move(done)});
  if (!first) {
    return;
  }
  probe_->Send("Page.getLayoutMetrics", base::DictValue(),
               base::BindOnce(&FrameHitTester::GotMetrics, weak_factory_.GetWeakPtr(),
                              generation_, session),
               session);
}

void FrameHitTester::GotMetrics(uint64_t generation,
                                std::string session,
                                CdpResult result) {
  if (generation != generation_) {
    return;
  }
  gfx::Vector2dF scroll;
  if (result.has_value()) {
    if (const base::DictValue* visual =
            result->FindDict("cssVisualViewport")) {
      scroll.set_x(visual->FindDouble("pageX").value_or(0));
      scroll.set_y(visual->FindDouble("pageY").value_or(0));
    }
  }
  scrolls_[session] = scroll;
  auto it = pending_metrics_.find(session);
  if (it == pending_metrics_.end()) {
    return;
  }
  std::vector<PendingHit> waiters = std::move(it->second);
  pending_metrics_.erase(it);
  auto self = weak_factory_.GetWeakPtr();
  for (PendingHit& waiter : waiters) {
    if (!self || generation != generation_) {
      std::move(waiter.done).Run(-1);
      continue;
    }
    Locate(waiter.frame, waiter.global, waiter.depth, scroll,
           std::move(waiter.done));
  }
}

void FrameHitTester::Locate(int frame,
            gfx::PointF global,
            int depth,
            gfx::Vector2dF scroll,
            HitDone done) {
  const AxFrame& at = model_->frames[frame];
  const float zoom = frame == 0 || !(at.zoom > 0) ? 1.0f : at.zoom;
  const gfx::Vector2dF origin = frame == 0 ? gfx::Vector2dF() : at.origin;
  const double x =
      std::round((global.x() - origin.x()) / zoom + scroll.x());
  const double y =
      std::round((global.y() - origin.y()) / zoom + scroll.y());
  if (!std::isfinite(x) || !std::isfinite(y) || std::abs(x) > 1e6 ||
      std::abs(y) > 1e6) {
    return std::move(done).Run(-1);
  }
  probe_->Send("DOM.getNodeForLocation",
               base::DictValue()
                   .Set("x", static_cast<int>(x))
                   .Set("y", static_cast<int>(y))
                   .Set("includeUserAgentShadowDOM", false)
                   .Set("ignorePointerEventsNone", false),
               base::BindOnce(&FrameHitTester::Located, weak_factory_.GetWeakPtr(),
                              generation_, frame, global, depth, std::move(done)),
               model_->frames[frame].session);
}

void FrameHitTester::Located(uint64_t generation,
             int frame,
             gfx::PointF global,
             int depth,
             HitDone done,
             CdpResult result) {
  if (generation != generation_ || !probe_ || !model_ || !result.has_value()) {
    return std::move(done).Run(-1);
  }
  std::optional<int> node = result->FindInt("backendNodeId");
  const std::string* token = result->FindString("frameId");
  const int in_frame = token ? model_->FrameWithToken(*token) : -1;
  const int item =
      node && in_frame >= 0 ? model_->Find(in_frame, *node) : -1;
  if (item < 0 || depth >= kMaxHitDepth) {
    return std::move(done).Run(item);
  }
  const int child = model_->items[item].frame_host
                        ? model_->ChildFrameOfHost(item)
                        : -1;
  if (child > 0 && model_->frames[child].reachable &&
      model_->frames[child].session != model_->frames[frame].session) {
    return HitIn(child, global, depth + 1, std::move(done));
  }
  std::move(done).Run(item);
}

}
