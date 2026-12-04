// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_screenshot.h"

#include <algorithm>
#include <cmath>
#include <deque>
#include <memory>
#include <utility>
#include <vector>

#include "base/base64.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/location.h"
#include "base/memory/weak_ptr.h"
#include "base/no_destructor.h"
#include "base/task/sequenced_task_runner.h"
#include "base/task/thread_pool.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "chrome/browser/ardia/ac_cli_screenshot_frames.h"
#include "chrome/browser/ardia/ac_engine.h"
#include "components/viz/common/frame_sinks/copy_output_result.h"
#include "content/public/browser/host_zoom_map.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/render_widget_host_view.h"
#include "content/public/browser/visibility.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_observer.h"
#include "third_party/blink/public/common/page/page_zoom.h"
#include "third_party/skia/include/core/SkBitmap.h"
#include "ui/gfx/codec/jpeg_codec.h"
#include "ui/gfx/codec/png_codec.h"
#include "ui/gfx/codec/webp_codec.h"
#include "ui/gfx/geometry/rect_conversions.h"
#include "ui/gfx/geometry/size_conversions.h"

namespace ardia {
namespace {

constexpr base::TimeDelta kFrameWait = base::Milliseconds(1500);
constexpr base::TimeDelta kCopyDeadline = base::Seconds(4);
constexpr base::TimeDelta kQueueDeadline = base::Seconds(10);
constexpr size_t kMaxActiveScreenshots = 4;
constexpr size_t kMaxQueuedScreenshots = 16;

class ScreenshotJob;

size_t& ActiveScreenshots() {
  static size_t active = 0;
  return active;
}

std::deque<base::WeakPtr<ScreenshotJob>>& QueuedScreenshots() {
  static base::NoDestructor<std::deque<base::WeakPtr<ScreenshotJob>>> queue;
  return *queue;
}

void PumpScreenshotQueue();

void ReleaseActiveScreenshotSlot() {
  if (ActiveScreenshots() > 0) {
    --ActiveScreenshots();
  }
  PumpScreenshotQueue();
}

class ScreenshotSlot {
 public:
  explicit ScreenshotSlot(scoped_refptr<base::SequencedTaskRunner> runner)
      : runner_(std::move(runner)) {
    ++ActiveScreenshots();
  }

  ~ScreenshotSlot() {
    runner_->PostTask(FROM_HERE, base::BindOnce(&ReleaseActiveScreenshotSlot));
  }

 private:
  scoped_refptr<base::SequencedTaskRunner> runner_;
};

const char* CopyErrorName(content::CopyFromSurfaceError error) {
  switch (error) {
    case content::CopyFromSurfaceError::kNotImplemented:
      return "not-implemented";
    case content::CopyFromSurfaceError::kFrameGone:
      return "frame-gone";
    case content::CopyFromSurfaceError::kTimeout:
      return "timeout";
    case content::CopyFromSurfaceError::kEmbeddingTokenChanged:
      return "embedding-changed";
    case content::CopyFromSurfaceError::kVizSentEmptyBitmap:
      return "empty-bitmap";
    case content::CopyFromSurfaceError::kUnknownVizError:
    case content::CopyFromSurfaceError::kUnknown:
      return "unknown";
  }
  return "unknown";
}

const char* FormatName(ScreenshotFormat format) {
  switch (format) {
    case ScreenshotFormat::kPng:
      return "png";
    case ScreenshotFormat::kJpeg:
      return "jpeg";
    case ScreenshotFormat::kWebp:
      return "webp";
  }
  return "jpeg";
}

base::expected<std::string, std::string> Encode(
    [[maybe_unused]] std::shared_ptr<ScreenshotSlot> slot,
    SkBitmap bitmap,
    ScreenshotFormat format,
    int quality,
    size_t max_encoded) {
  std::optional<std::vector<uint8_t>> bytes;
  switch (format) {
    case ScreenshotFormat::kPng:
      bytes = gfx::PNGCodec::FastEncodeBGRASkBitmap(bitmap, true);
      break;
    case ScreenshotFormat::kJpeg:
      bytes = gfx::JPEGCodec::Encode(bitmap, quality);
      break;
    case ScreenshotFormat::kWebp: {
      const int method = quality >= 100 ? 0 : 2;
      bytes = gfx::WebpCodec::Encode(bitmap, quality, method);
      if (bytes && (bytes->size() + 2) / 3 * 4 > max_encoded && quality < 100) {
        if (auto smaller = gfx::WebpCodec::Encode(bitmap, quality, 3);
            smaller && smaller->size() < bytes->size()) {
          bytes = std::move(smaller);
        }
      }
      break;
    }
  }
  if (!bytes) {
    return base::unexpected("the screenshot couldn't be encoded");
  }
  if ((bytes->size() + 2) / 3 * 4 > max_encoded) {
    return base::unexpected(kScreenshotTooBig);
  }
  return base::ok(base::Base64Encode(*bytes));
}

void PruneDeadQueuedScreenshots() {
  auto& queue = QueuedScreenshots();
  std::erase_if(queue, [](const base::WeakPtr<ScreenshotJob>& job) {
    return !job;
  });
}

class ScreenshotJob : public content::WebContentsObserver {
 public:
  static void Start(content::WebContents* contents,
                    ScreenshotOptions options,
                    ScreenshotDone done) {
    (new ScreenshotJob(contents, std::move(options), std::move(done)))->Begin();
  }

  void WebContentsDestroyed() override { Fail("the tab closed"); }

  ~ScreenshotJob() override {
    if (op_id_) {
      FinishCliOp(op_id_);
    }
    slot_.reset();
  }

  void ActivateFromQueue() {
    queue_timer_.Stop();
    if (!done_) {
      slot_.reset();
      return;
    }
    StartCapture();
  }

  void AcquireSlotForQueue(std::shared_ptr<ScreenshotSlot> slot) {
    slot_ = std::move(slot);
  }

 private:
  ScreenshotJob(content::WebContents* contents,
                ScreenshotOptions options,
                ScreenshotDone done)
      : content::WebContentsObserver(contents),
        options_(std::move(options)),
        done_(std::move(done)),
        runner_(base::SequencedTaskRunner::GetCurrentDefault()) {}

  void Begin() {
    ++CliCounts().screenshots;
    content::WebContents* contents = web_contents();
    content::RenderWidgetHostView* view =
        contents ? contents->GetRenderWidgetHostView() : nullptr;
    if (!view) {
      return Fail("the tab has no page view to capture");
    }
    if (std::optional<std::string> refused = Refusal()) {
      return Fail(*refused);
    }
    policy_ = std::make_unique<CliPolicyWatch>(
        contents, base::BindRepeating(&ScreenshotJob::PolicyChanged,
                                      weak_factory_.GetWeakPtr()));
    if (!options_.owner.empty()) {
      op_id_ = RegisterCliOp(
          options_.owner,
          base::BindOnce(&ScreenshotJob::Fail, weak_factory_.GetWeakPtr(),
                         std::string(kScreenshotCancelled)));
    }
    if (ActiveScreenshots() >= kMaxActiveScreenshots) {
      PruneDeadQueuedScreenshots();
      if (QueuedScreenshots().size() >= kMaxQueuedScreenshots) {
        return Fail(kScreenshotQueueFull);
      }
      QueuedScreenshots().push_back(weak_factory_.GetWeakPtr());
      queue_timer_.Start(
          FROM_HERE, kQueueDeadline,
          base::BindOnce(&ScreenshotJob::Fail, weak_factory_.GetWeakPtr(),
                         std::string(kScreenshotQueueTimedOut)));
      return;
    }
    slot_ = std::make_shared<ScreenshotSlot>(runner_);
    StartCapture();
  }

  void StartCapture() {
    content::WebContents* contents = web_contents();
    content::RenderWidgetHostView* view =
        contents ? contents->GetRenderWidgetHostView() : nullptr;
    if (!view) {
      return Fail("the tab has no page view to capture");
    }
    if (std::optional<std::string> refused = Refusal()) {
      return Fail(*refused);
    }
    ScreenshotFrameTracker& tracker = ScreenshotFrameTracker::For(contents);
    hidden_ = !TabDrawsOnScreen(contents);
    if (hidden_) {
      ++CliCounts().screenshots_hidden;
    }
    capture_ = contents->IncrementCapturerCount(gfx::Size(), true, false, false);
    if (!options_.fresh_frame) {
      if (!hidden_ && tracker.CanReuseCommittedFrame()) {
        instant_attempted_ = true;
        start_generation_ = tracker.generation();
        Copy();
        return;
      }
      ++CliCounts().screenshots_instant_fallbacks;
    }
    RequestFrame();
  }

  void RequestFrame() {
    content::WebContents* contents = web_contents();
    if (!contents || contents->IsBeingDestroyed()) {
      return Fail("the tab closed");
    }
    const uint64_t request_id = ++frame_request_id_;
    ScreenshotFrameTracker& tracker = ScreenshotFrameTracker::For(contents);
    const uint64_t started_generation = tracker.generation();
    if (!hidden_) {
      tracker.WatchPresentation();
    }
    waiting_frame_ = true;
    frame_timer_.Start(FROM_HERE, kFrameWait,
                       base::BindOnce(&ScreenshotJob::FrameReady,
                                      weak_factory_.GetWeakPtr(), request_id,
                                      started_generation, false));
    contents->GetPrimaryMainFrame()->InsertVisualStateCallback(base::BindOnce(
        &ScreenshotJob::FrameReady, weak_factory_.GetWeakPtr(), request_id,
        started_generation));
  }

  void FrameReady(uint64_t request_id,
                  uint64_t started_generation,
                  bool committed) {
    if (!waiting_frame_ || request_id != frame_request_id_) {
      return;
    }
    waiting_frame_ = false;
    frame_timer_.Stop();
    frame_committed_ = frame_committed_ || committed;
    fresh_generation_ = committed ? started_generation : 0;
    Copy();
  }

  std::optional<std::string> Refusal() {
    if (std::optional<std::string> refused = CliTabRefusal(web_contents())) {
      return refused;
    }
    if (CliAnyFrameRefused(web_contents())) {
      return "a frame in this tab can't be captured";
    }
    return std::nullopt;
  }

  void Copy() {
    content::WebContents* contents = web_contents();
    content::RenderWidgetHostView* view =
        contents ? contents->GetRenderWidgetHostView() : nullptr;
    if (!view) {
      return Fail("the tab lost its page view");
    }
    if (std::optional<std::string> refused = Refusal()) {
      return Fail(*refused);
    }
    const gfx::Size view_size = view->GetViewBounds().size();
    if (view_size.IsEmpty()) {
      return Fail("the tab's page view has no size");
    }
    const double zoom = blink::ZoomLevelToZoomFactor(
        content::HostZoomMap::GetZoomLevel(contents));
    gfx::Rect source(view_size);
    if (options_.clip) {
      gfx::RectF dip = *options_.clip;
      if (!options_.clip_in_dips) {
        dip.Scale(static_cast<float>(zoom));
      }
      source = gfx::ToEnclosingRect(dip);
      source.Intersect(gfx::Rect(view_size));
      if (source.IsEmpty()) {
        return Fail("the clip is outside the visible page");
      }
    }
    const float scale = static_cast<float>(view->GetDeviceScaleFactor() *
                                           std::clamp(options_.scale, 0.1, 4.0));
    const gfx::Size natural =
        ComputeScreenshotOutputSize(source.size(), scale, 0);
    const gfx::Size output =
        ComputeScreenshotOutputSize(source.size(), scale, options_.max_edge);
    downscaled_ = options_.max_edge > 0 &&
                  (output.width() < natural.width() ||
                   output.height() < natural.height());
    view->CopyFromSurface(
        source, output, kCopyDeadline,
        base::BindOnce(
            [](scoped_refptr<base::SequencedTaskRunner> runner,
               base::WeakPtr<ScreenshotJob> job,
               std::shared_ptr<ScreenshotSlot> slot,
               const content::CopyFromSurfaceResult& result) {
              std::optional<SkBitmap> bitmap;
              std::string error;
              if (result.has_value()) {
                bitmap = result->bitmap;
              } else {
                error = CopyErrorName(result.error());
              }
              runner->PostTask(
                  FROM_HERE,
                  base::BindOnce(&ScreenshotJob::Copied, job, std::move(slot),
                                 std::move(bitmap), error));
            },
            runner_, weak_factory_.GetWeakPtr(), slot_));
  }

  void PolicyChanged() {
    if (ScreenshotFrameTracker* tracker =
            ScreenshotFrameTracker::Find(web_contents())) {
      tracker->MarkDirty();
    }
    if (std::optional<std::string> refused = Refusal()) {
      Fail(*refused);
    }
  }

  void Copied(std::shared_ptr<ScreenshotSlot> slot,
              std::optional<SkBitmap> bitmap,
              std::string error) {
    ScreenshotFrameTracker* tracker =
        ScreenshotFrameTracker::Find(web_contents());
    const bool instant_stale =
        instant_attempted_ && !frame_committed_ &&
        (!tracker || tracker->generation() != start_generation_);
    if (!bitmap || bitmap->drawsNothing() || instant_stale) {
      if (instant_attempted_) {
        instant_attempted_ = false;
        ++CliCounts().screenshots_instant_fallbacks;
        return RequestFrame();
      }
      if (!retried_) {
        retried_ = true;
        return RequestFrame();
      }
      return Fail("the page's surface couldn't be copied (" +
                  (error.empty() ? std::string("empty") : error) + ")");
    }
    if (instant_attempted_) {
      ++CliCounts().screenshots_instant;
    } else {
      MarkFreshFrameReusable();
    }
    if (downscaled_) {
      ++CliCounts().screenshots_downscaled;
    }
    width_ = bitmap->width();
    height_ = bitmap->height();
    capture_.RunAndReset();
    base::ThreadPool::PostTaskAndReplyWithResult(
        FROM_HERE,
        {base::TaskPriority::USER_VISIBLE,
         base::TaskShutdownBehavior::SKIP_ON_SHUTDOWN},
        base::BindOnce(&Encode, std::move(slot), std::move(*bitmap),
                       options_.format, options_.quality,
                       options_.max_encoded_bytes),
        base::BindOnce(&ScreenshotJob::Encoded, weak_factory_.GetWeakPtr()));
  }

  void MarkFreshFrameReusable() {
    content::WebContents* contents = web_contents();
    if (!fresh_generation_ || hidden_ || !contents ||
        !TabDrawsOnScreen(contents) || Refusal()) {
      return;
    }
    ScreenshotFrameTracker::For(contents).MarkCopiedFreshFrame(
        fresh_generation_);
  }

  void Encoded(base::expected<std::string, std::string> data) {
    if (!data.has_value()) {
      return Fail(data.error());
    }
    if (std::optional<std::string> refused = Refusal()) {
      return Fail(*refused);
    }
    base::DictValue out;
    out.Set("data", std::move(*data));
    out.Set("format", FormatName(options_.format));
    out.Set("width", width_);
    out.Set("height", height_);
    out.Set("hidden", hidden_);
    out.Set("freshFrame", frame_committed_);
    Finish(std::move(out));
  }

  void Fail(const std::string& why) {
    if (!done_) {
      return;
    }
    ++CliCounts().screenshots_failed;
    Finish(base::unexpected(why));
  }

  void Finish(base::expected<base::DictValue, std::string> outcome) {
    if (!done_) {
      return;
    }
    ScreenshotDone done = std::move(done_);
    waiting_frame_ = false;
    frame_timer_.Stop();
    queue_timer_.Stop();
    weak_factory_.InvalidateWeakPtrs();
    Observe(nullptr);
    capture_.RunAndReset();
    slot_.reset();
    runner_->PostTask(FROM_HERE,
                      base::BindOnce(std::move(done), std::move(outcome)));
    runner_->DeleteSoon(FROM_HERE, this);
  }

  ScreenshotOptions options_;
  ScreenshotDone done_;
  scoped_refptr<base::SequencedTaskRunner> runner_;
  base::ScopedClosureRunner capture_;
  base::OneShotTimer frame_timer_;
  base::OneShotTimer queue_timer_;
  bool waiting_frame_ = false;
  bool frame_committed_ = false;
  bool retried_ = false;
  bool hidden_ = false;
  bool instant_attempted_ = false;
  bool downscaled_ = false;
  uint64_t start_generation_ = 0;
  uint64_t fresh_generation_ = 0;
  uint64_t frame_request_id_ = 0;
  std::shared_ptr<ScreenshotSlot> slot_;
  int op_id_ = 0;
  std::unique_ptr<CliPolicyWatch> policy_;
  int width_ = 0;
  int height_ = 0;
  base::WeakPtrFactory<ScreenshotJob> weak_factory_{this};
};

void PumpScreenshotQueue() {
  auto& queue = QueuedScreenshots();
  auto runner = base::SequencedTaskRunner::GetCurrentDefault();
  while (ActiveScreenshots() < kMaxActiveScreenshots && !queue.empty()) {
    base::WeakPtr<ScreenshotJob> next = std::move(queue.front());
    queue.pop_front();
    if (!next) {
      continue;
    }
    next->AcquireSlotForQueue(std::make_shared<ScreenshotSlot>(runner));
    runner->PostTask(FROM_HERE,
                     base::BindOnce(&ScreenshotJob::ActivateFromQueue, next));
  }
}

}

bool ScreenshotFailureIsFinal(std::string_view error) {
  return error == kScreenshotTooBig || error == kScreenshotQueueFull ||
         error == kScreenshotQueueTimedOut || error == kScreenshotCancelled;
}

void CaptureTabScreenshot(content::WebContents* contents,
                          ScreenshotOptions options,
                          ScreenshotDone done) {
  if (!contents || contents->IsBeingDestroyed()) {
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE,
        base::BindOnce(std::move(done), base::unexpected("the tab is gone")));
    return;
  }
  ScreenshotJob::Start(contents, std::move(options), std::move(done));
}

}
