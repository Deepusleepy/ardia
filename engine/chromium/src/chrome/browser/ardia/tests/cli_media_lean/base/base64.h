#pragma once
#include <cstdint>
#include <string>
#include <vector>

namespace base {
inline std::string Base64Encode(const std::vector<uint8_t>& input) {
  static constexpr char kTable[] =
      "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  std::string out;
  out.reserve(((input.size() + 2) / 3) * 4);
  for (size_t i = 0; i < input.size(); i += 3) {
    uint32_t v = static_cast<uint32_t>(input[i]) << 16;
    if (i + 1 < input.size()) v |= static_cast<uint32_t>(input[i + 1]) << 8;
    if (i + 2 < input.size()) v |= static_cast<uint32_t>(input[i + 2]);
    out.push_back(kTable[(v >> 18) & 63]);
    out.push_back(kTable[(v >> 12) & 63]);
    out.push_back(i + 1 < input.size() ? kTable[(v >> 6) & 63] : '=');
    out.push_back(i + 2 < input.size() ? kTable[v & 63] : '=');
  }
  return out;
}
}
