#pragma once
#include <cstdint>
#include <functional>
#include <optional>
#include <utility>
#include <vector>
#include "third_party/skia/include/core/SkBitmap.h"

namespace gfx {
struct WebpCodec {
  static inline int last_quality = -1;
  static inline int last_method = -1;
  static inline std::vector<std::pair<int, int>> calls;
  static inline std::function<std::optional<std::vector<uint8_t>>(
      const SkBitmap&,
      int,
      int)>
      override_encode;

  static void ResetCalls() {
    last_quality = -1;
    last_method = -1;
    calls.clear();
    override_encode = nullptr;
  }

  static std::optional<std::vector<uint8_t>> Encode(const SkBitmap& bitmap,
                                                    int quality,
                                                    int method = -1) {
    last_quality = quality;
    last_method = method;
    calls.emplace_back(quality, method);
    if (override_encode) return override_encode(bitmap, quality, method);
    if (bitmap.drawsNothing()) return std::nullopt;
    return std::vector<uint8_t>{0x52, 0x49, 0x46, 0x46, 0x10, 0x00, 0x00, 0x00,
                                0x57, 0x45, 0x42, 0x50};
  }
};
}
