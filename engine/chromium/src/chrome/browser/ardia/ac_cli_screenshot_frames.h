// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_SCREENSHOT_FRAMES_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_SCREENSHOT_FRAMES_H_

#include <cstdint>
#include <memory>

#include "base/memory/weak_ptr.h"
#include "content/public/browser/web_contents_observer.h"

namespace content {
class WebContents;
}

namespace ardia {

class CliPolicyWatch;

bool HasCrossProcessFrame(content::WebContents* contents);

class ScreenshotFrameTracker : public content::WebContentsObserver {
 public:
  static ScreenshotFrameTracker& For(content::WebContents* contents);
  static ScreenshotFrameTracker* Find(content::WebContents* contents);

  explicit ScreenshotFrameTracker(content::WebContents* contents);
  ScreenshotFrameTracker(const ScreenshotFrameTracker&) = delete;
  ScreenshotFrameTracker& operator=(const ScreenshotFrameTracker&) = delete;
  ~ScreenshotFrameTracker() override;

  uint64_t generation() const { return generation_; }
  bool CanReuseCommittedFrame();
  void WatchPresentation();
  void MarkCopiedFreshFrame(uint64_t started_generation);
  void MarkDirty();

  void DidStartNavigation(content::NavigationHandle*) override;
  void DidFinishNavigation(content::NavigationHandle*) override;
  void PrimaryPageChanged(content::Page&) override;
  void RenderFrameCreated(content::RenderFrameHost*) override;
  void RenderFrameDeleted(content::RenderFrameHost*) override;
  void RenderFrameHostChanged(content::RenderFrameHost*,
                              content::RenderFrameHost*) override;
  void OnVisibilityChanged(content::Visibility) override;
  void WebContentsDestroyed() override;

 private:
  void Presented(uint64_t requested_generation, bool presented);

  uint64_t generation_ = 1;
  uint64_t copied_generation_ = 0;
  uint64_t presented_generation_ = 0;
  uint64_t presentation_requested_generation_ = 0;
  std::unique_ptr<CliPolicyWatch> policy_;
  base::WeakPtrFactory<ScreenshotFrameTracker> weak_factory_{this};
};

}

#endif
