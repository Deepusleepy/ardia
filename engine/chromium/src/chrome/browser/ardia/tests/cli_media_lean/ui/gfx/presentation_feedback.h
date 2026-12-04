#pragma once
#include <cstdint>

namespace gfx {

struct PresentationFeedback {
  enum Flags {
    kVSync = 1 << 0,
    kHWClock = 1 << 1,
    kHWCompletion = 1 << 2,
    kZeroCopy = 1 << 3,
    kFailure = 1 << 4,
  };

  static PresentationFeedback Failure() { return {Flags::kFailure}; }
  static PresentationFeedback Presented() { return {Flags::kVSync}; }

  bool failed() const { return !!(flags & Flags::kFailure); }

  uint32_t flags = 0;
};

}
