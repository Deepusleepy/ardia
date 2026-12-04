#pragma once
#include <cstdint>
#include <string_view>
#include <vector>

namespace base {

template <typename T>
class span {
 public:
  span() = default;
  span(const T* p, size_t n) : p_(p), n_(n) {}
  const T* data() const { return p_; }
  size_t size() const { return n_; }
 private:
  const T* p_ = nullptr;
  size_t n_ = 0;
};

inline std::string_view as_string_view(span<const uint8_t> s) {
  return std::string_view(reinterpret_cast<const char*>(s.data()), s.size());
}

inline span<const uint8_t> as_byte_span(std::string_view s) {
  return span<const uint8_t>(reinterpret_cast<const uint8_t*>(s.data()), s.size());
}

}
