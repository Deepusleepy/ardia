#pragma once
#include <cstdint>
#include <optional>
#include <vector>
#include "third_party/skia/include/core/SkBitmap.h"

namespace gfx {
struct JPEGCodec {
  static std::optional<std::vector<uint8_t>> Encode(const SkBitmap& bitmap, int) {
    if (bitmap.drawsNothing()) return std::nullopt;
    return std::vector<uint8_t>{0xff, 0xd8, 0xff, 0xd9};
  }
};
}
