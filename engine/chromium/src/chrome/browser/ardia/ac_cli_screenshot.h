// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_SCREENSHOT_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_SCREENSHOT_H_

#include <cstddef>
#include <optional>
#include <string>
#include <string_view>

#include "base/functional/callback.h"
#include "base/types/expected.h"
#include "base/values.h"
#include "ui/gfx/geometry/rect_f.h"
#include "ui/gfx/geometry/size.h"

namespace content {
class WebContents;
}

namespace ardia {

inline constexpr char kScreenshotTooBig[] =
    "the screenshot is too big to send; ask for jpeg, webp, a lower quality, a "
    "clip or a smaller scale";
inline constexpr char kScreenshotQueueFull[] = "too many screenshots in flight";
inline constexpr char kScreenshotQueueTimedOut[] =
    "timed out waiting for a screenshot slot";
inline constexpr char kScreenshotCancelled[] = "cancelled";

enum class ScreenshotFormat {
  kPng,
  kJpeg,
  kWebp,
};

struct ScreenshotOptions {
  ScreenshotFormat format = ScreenshotFormat::kJpeg;
  int quality = 80;
  std::optional<gfx::RectF> clip;
  bool clip_in_dips = false;
  double scale = 1.0;
  int max_edge = 0;
  bool fresh_frame = true;
  std::string owner;
  size_t max_encoded_bytes = 64 * 1024 * 1024;
};

gfx::Size ComputeScreenshotOutputSize(gfx::Size source,
                                      float scale,
                                      int max_edge);

using ScreenshotDone =
    base::OnceCallback<void(base::expected<base::DictValue, std::string>)>;

void CaptureTabScreenshot(content::WebContents* contents,
                          ScreenshotOptions options,
                          ScreenshotDone done);

bool ScreenshotFailureIsFinal(std::string_view error);

bool TabDrawsOnScreen(content::WebContents* contents);

std::optional<ScreenshotOptions> ScreenshotOptionsFromCdp(
    const base::DictValue& params);

std::optional<ScreenshotOptions> ScreenshotOptionsFromArgs(
    const base::DictValue& args,
    std::string* error);

}

#endif
