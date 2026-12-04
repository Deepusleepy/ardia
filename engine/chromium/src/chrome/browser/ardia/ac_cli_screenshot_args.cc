// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_screenshot.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <optional>
#include <string>
#include <utility>

#include "base/functional/bind.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "chrome/browser/ardia/ac_engine.h"
#include "content/public/browser/visibility.h"
#include "content/public/browser/web_contents.h"
#include "ui/gfx/geometry/size_conversions.h"

namespace ardia {
namespace {

constexpr int kMinMaxEdge = 64;
constexpr int kMaxSide = 8192;
constexpr int64_t kMaxPixels = 40'000'000;
constexpr size_t kMaxCliEncodedBytes = 960 * 1024;

std::optional<ScreenshotFormat> ParseScreenshotFormat(
    const std::string& format) {
  if (format == "png") {
    return ScreenshotFormat::kPng;
  }
  if (format == "jpeg") {
    return ScreenshotFormat::kJpeg;
  }
  if (format == "webp") {
    return ScreenshotFormat::kWebp;
  }
  return std::nullopt;
}

std::optional<gfx::RectF> ClipFrom(const base::DictValue* clip) {
  if (!clip) {
    return std::nullopt;
  }
  const std::optional<double> x = clip->FindDouble("x");
  const std::optional<double> y = clip->FindDouble("y");
  const std::optional<double> width = clip->FindDouble("width");
  const std::optional<double> height = clip->FindDouble("height");
  if (!x || !y || !width || !height || !std::isfinite(*x) ||
      !std::isfinite(*y) || !std::isfinite(*width) || !std::isfinite(*height) ||
      *width <= 0 || *height <= 0 || *width > 1e5 || *height > 1e5 ||
      std::abs(*x) > 1e6 || std::abs(*y) > 1e6) {
    return std::nullopt;
  }
  return gfx::RectF(*x, *y, *width, *height);
}

}

gfx::Size ComputeScreenshotOutputSize(gfx::Size source,
                                      float scale,
                                      int max_edge) {
  gfx::Size output =
      gfx::ToCeiledSize(gfx::ScaleSize(gfx::SizeF(source), scale));
  if (max_edge > 0) {
    const int width = output.width();
    const int height = output.height();
    const int longest = std::max(width, height);
    if (longest > max_edge) {
      if (width >= height) {
        const int scaled_height = std::max(
            1, static_cast<int>(static_cast<int64_t>(height) * max_edge /
                                width));
        output = gfx::Size(max_edge, scaled_height);
      } else {
        const int scaled_width = std::max(
            1, static_cast<int>(static_cast<int64_t>(width) * max_edge /
                                height));
        output = gfx::Size(scaled_width, max_edge);
      }
    }
  }
  if (output.width() > kMaxSide || output.height() > kMaxSide ||
      static_cast<int64_t>(output.width()) * output.height() > kMaxPixels) {
    const double shrink = std::min(
        {static_cast<double>(kMaxSide) / output.width(),
         static_cast<double>(kMaxSide) / output.height(),
         std::sqrt(static_cast<double>(kMaxPixels) /
                   (static_cast<double>(output.width()) * output.height()))});
    output = gfx::ToFlooredSize(gfx::ScaleSize(gfx::SizeF(output), shrink));
  }
  output.SetToMax(gfx::Size(1, 1));
  return output;
}

bool TabDrawsOnScreen(content::WebContents* contents) {
  return contents && !contents->IsBeingDestroyed() &&
         contents->GetVisibility() == content::Visibility::VISIBLE;
}

std::optional<ScreenshotOptions> ScreenshotOptionsFromCdp(
    const base::DictValue& params) {
  ScreenshotOptions options;
  const std::string* format = params.FindString("format");
  if (format) {
    std::optional<ScreenshotFormat> parsed = ParseScreenshotFormat(*format);
    if (!parsed) {
      return std::nullopt;
    }
    options.format = *parsed;
  } else {
    options.format = ScreenshotFormat::kPng;
  }
  if (params.FindBool("captureBeyondViewport").value_or(false) ||
      !params.FindBool("fromSurface").value_or(true)) {
    return std::nullopt;
  }
  options.clip_in_dips = true;
  options.quality = std::clamp(params.FindInt("quality").value_or(80), 0, 100);
  if (const base::DictValue* clip = params.FindDict("clip")) {
    options.clip = ClipFrom(clip);
    if (!options.clip) {
      return std::nullopt;
    }
    const std::optional<double> scale = clip->FindDouble("scale");
    if (scale && (!std::isfinite(*scale) || *scale <= 0 || *scale > 4)) {
      return std::nullopt;
    }
    options.scale = scale.value_or(1.0);
  }
  return options;
}

std::optional<ScreenshotOptions> ScreenshotOptionsFromArgs(
    const base::DictValue& args,
    std::string* error) {
  ScreenshotOptions options;
  const std::string* format = args.FindString("format");
  if (format) {
    std::optional<ScreenshotFormat> parsed = ParseScreenshotFormat(*format);
    if (!parsed) {
      *error = "format must be png, jpeg or webp";
      return std::nullopt;
    }
    options.format = *parsed;
  } else {
    options.format = ScreenshotFormat::kJpeg;
  }
  const std::optional<int> quality = args.FindInt("quality");
  if (quality && (*quality < 1 || *quality > 100)) {
    *error = "quality must be 1 to 100";
    return std::nullopt;
  }
  options.quality = quality.value_or(80);
  if (const base::DictValue* clip = args.FindDict("clip")) {
    options.clip = ClipFrom(clip);
    if (!options.clip) {
      *error = "clip must be {x, y, width, height} in CSS pixels";
      return std::nullopt;
    }
  }
  const std::optional<double> scale = args.FindDouble("scale");
  if (scale && (!std::isfinite(*scale) || *scale < 0.1 || *scale > 4)) {
    *error = "scale must be 0.1 to 4";
    return std::nullopt;
  }
  options.scale = scale.value_or(1.0);
  if (const base::Value* max_edge = args.Find("maxEdge")) {
    std::optional<int> parsed;
    if (max_edge->is_int()) {
      parsed = max_edge->GetInt();
    } else if (max_edge->is_double()) {
      const double value = max_edge->GetDouble();
      if (std::isfinite(value) && std::trunc(value) == value &&
          value >= kMinMaxEdge && value <= kMaxSide) {
        parsed = static_cast<int>(value);
      }
    }
    if (!parsed || *parsed < kMinMaxEdge || *parsed > kMaxSide) {
      *error = "maxEdge must be an integer from 64 to 8192";
      return std::nullopt;
    }
    options.max_edge = *parsed;
  }
  if (const base::Value* fresh_frame = args.Find("freshFrame")) {
    if (!fresh_frame->is_bool()) {
      *error = "freshFrame must be true or false";
      return std::nullopt;
    }
    options.fresh_frame = fresh_frame->GetBool();
  }
  options.owner = args.FindString("owner") ? *args.FindString("owner") : "";
  if (!options.owner.empty() && !ValidCliOwner(options.owner)) {
    *error = "bad owner";
    return std::nullopt;
  }
  options.max_encoded_bytes = kMaxCliEncodedBytes;
  return options;
}

}

AC_ARGS_CALL(ac_cli_screenshot) {
  ardia::Reply out = call.TakeReply();
  std::optional<int> tab = call.args().FindInt("tab");
  content::WebContents* contents = tab ? ardia::TabWithId(*tab) : nullptr;
  if (std::optional<std::string> refused = ardia::CliTabRefusal(contents)) {
    return out.Error(*refused);
  }
  std::string error;
  std::optional<ardia::ScreenshotOptions> options =
      ardia::ScreenshotOptionsFromArgs(call.args(), &error);
  if (!options) {
    return out.Error(error);
  }
  ardia::CaptureTabScreenshot(
      contents, std::move(*options),
      base::BindOnce(
          [](ardia::Reply out,
             base::expected<base::DictValue, std::string> outcome) {
            if (!outcome.has_value()) {
              return out.Error(outcome.error());
            }
            out.Send(std::move(outcome.value()));
          },
          std::move(out)));
}
