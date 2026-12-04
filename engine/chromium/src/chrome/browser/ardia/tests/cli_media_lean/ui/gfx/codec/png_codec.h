#pragma once
#include <cstdint>
#include <optional>
#include <vector>
#include "third_party/skia/include/core/SkBitmap.h"

namespace gfx {
struct PNGCodec {
  static std::optional<std::vector<uint8_t>> FastEncodeBGRASkBitmap(
      const SkBitmap& bitmap, bool) {
    if (bitmap.drawsNothing()) return std::nullopt;
    return std::vector<uint8_t>{0x89, 0x50, 0x4e, 0x47};
  }
};
}
