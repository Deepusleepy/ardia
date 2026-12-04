#pragma once
#include <memory>
#include "base/functional/callback.h"

namespace base {

template <typename T>
std::unique_ptr<T> WrapUnique(T* ptr) {
  return std::unique_ptr<T>(ptr);
}

}
