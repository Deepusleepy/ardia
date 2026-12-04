// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_screenshot_frames.h"

#include <map>
#include <memory>

#include "base/functional/bind.h"
#include "base/no_destructor.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/render_process_host.h"
#include "content/public/browser/render_widget_host.h"
#include "content/public/browser/web_contents.h"

namespace ardia {
namespace {

std::map<content::WebContents*, std::unique_ptr<ScreenshotFrameTracker>>&
Trackers() {
  static base::NoDestructor<
      std::map<content::WebContents*, std::unique_ptr<ScreenshotFrameTracker>>>
      trackers;
  return *trackers;
}

}

bool HasCrossProcessFrame(content::WebContents* contents) {
  if (!contents || contents->IsBeingDestroyed()) {
    return true;
  }
  content::RenderFrameHost* main = contents->GetPrimaryMainFrame();
  if (!main) {
    return true;
  }
  content::RenderProcessHost* process = main->GetProcess();
  bool cross_process = false;
  main->ForEachRenderFrameHostWithAction([&](content::RenderFrameHost* frame) {
    if (frame->GetProcess() != process) {
      cross_process = true;
      return content::RenderFrameHost::FrameIterationAction::kStop;
    }
    return content::RenderFrameHost::FrameIterationAction::kContinue;
  });
  return cross_process;
}

ScreenshotFrameTracker& ScreenshotFrameTracker::For(
    content::WebContents* contents) {
  auto& map = Trackers();
  auto it = map.find(contents);
  if (it == map.end()) {
    it = map.emplace(contents,
                     std::make_unique<ScreenshotFrameTracker>(contents))
             .first;
  }
  return *it->second;
}

ScreenshotFrameTracker* ScreenshotFrameTracker::Find(
    content::WebContents* contents) {
  auto& map = Trackers();
  auto it = map.find(contents);
  return it == map.end() ? nullptr : it->second.get();
}

ScreenshotFrameTracker::ScreenshotFrameTracker(content::WebContents* contents)
    : content::WebContentsObserver(contents) {
  policy_ = std::make_unique<CliPolicyWatch>(
      contents, base::BindRepeating(&ScreenshotFrameTracker::MarkDirty,
                                    weak_factory_.GetWeakPtr()));
}

ScreenshotFrameTracker::~ScreenshotFrameTracker() = default;

bool ScreenshotFrameTracker::CanReuseCommittedFrame() {
  return copied_generation_ == generation_ &&
         presented_generation_ == generation_ &&
         !HasCrossProcessFrame(web_contents());
}

void ScreenshotFrameTracker::WatchPresentation() {
  content::WebContents* contents = web_contents();
  content::RenderFrameHost* main =
      contents ? contents->GetPrimaryMainFrame() : nullptr;
  content::RenderWidgetHost* widget =
      main ? main->GetRenderWidgetHost() : nullptr;
  if (!widget || presentation_requested_generation_ == generation_ ||
      presented_generation_ == generation_) {
    return;
  }
  presentation_requested_generation_ = generation_;
  widget->ForceRedrawAndNotifyPresentation(
      base::BindOnce(&ScreenshotFrameTracker::Presented,
                     weak_factory_.GetWeakPtr(), generation_));
}

void ScreenshotFrameTracker::Presented(uint64_t requested_generation,
                                       bool presented) {
  if (presentation_requested_generation_ == requested_generation) {
    presentation_requested_generation_ = 0;
  }
  if (presented && requested_generation == generation_) {
    presented_generation_ = requested_generation;
  }
}

void ScreenshotFrameTracker::MarkCopiedFreshFrame(uint64_t started_generation) {
  if (started_generation == generation_) {
    copied_generation_ = generation_;
  }
}

void ScreenshotFrameTracker::MarkDirty() {
  ++generation_;
}

void ScreenshotFrameTracker::DidStartNavigation(content::NavigationHandle*) {
  MarkDirty();
}

void ScreenshotFrameTracker::DidFinishNavigation(content::NavigationHandle*) {
  MarkDirty();
}

void ScreenshotFrameTracker::PrimaryPageChanged(content::Page&) {
  MarkDirty();
}

void ScreenshotFrameTracker::RenderFrameCreated(content::RenderFrameHost*) {
  MarkDirty();
}

void ScreenshotFrameTracker::RenderFrameDeleted(content::RenderFrameHost*) {
  MarkDirty();
}

void ScreenshotFrameTracker::RenderFrameHostChanged(content::RenderFrameHost*,
                                                    content::RenderFrameHost*) {
  MarkDirty();
}

void ScreenshotFrameTracker::OnVisibilityChanged(content::Visibility) {
  MarkDirty();
}

void ScreenshotFrameTracker::WebContentsDestroyed() {
  policy_.reset();
  weak_factory_.InvalidateWeakPtrs();
  content::WebContents* contents = web_contents();
  Observe(nullptr);
  Trackers().erase(contents);
}

}
