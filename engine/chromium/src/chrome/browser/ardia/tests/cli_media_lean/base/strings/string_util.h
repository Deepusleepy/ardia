#pragma once
#include <algorithm>
#include <cctype>
#include <cstdarg>
#include <cstdio>
#include <initializer_list>
#include <string>
#include <string_view>
#include <vector>

namespace base {

inline std::string StrCat(std::initializer_list<std::string_view> pieces) {
  std::string out;
  size_t total = 0;
  for (auto p : pieces) total += p.size();
  out.reserve(total);
  for (auto p : pieces) out.append(p);
  return out;
}

inline std::string NumberToString(int v) { return std::to_string(v); }
inline std::string NumberToString(size_t v) { return std::to_string(v); }

inline bool StringToInt(std::string_view input, int* out) {
  if (input.empty()) return false;
  size_t i = 0;
  bool neg = false;
  if (input[0] == '-') { neg = true; i = 1; }
  if (i >= input.size()) return false;
  int64_t val = 0;
  for (; i < input.size(); ++i) {
    if (input[i] < '0' || input[i] > '9') return false;
    val = val * 10 + (input[i] - '0');
    if (val > 2147483648LL) return false;
  }
  if (neg) val = -val;
  if (val < -2147483648LL || val > 2147483647LL) return false;
  *out = static_cast<int>(val);
  return true;
}

inline bool IsAsciiDigit(char c) { return c >= '0' && c <= '9'; }

inline bool IsAsciiAlphaNumeric(char c) {
  return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');
}

inline std::string ToLowerASCII(std::string_view s) {
  std::string out(s);
  for (char& c : out) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
  return out;
}

inline bool EqualsCaseInsensitiveASCII(std::string_view a, std::string_view b) {
  return ToLowerASCII(a) == ToLowerASCII(b);
}

enum TrimPositions { TRIM_NONE = 0, TRIM_LEADING = 1, TRIM_TRAILING = 2, TRIM_ALL = 3 };

inline std::string TrimWhitespaceASCII(std::string_view input, TrimPositions) {
  size_t b = 0;
  size_t e = input.size();
  while (b < e && std::isspace(static_cast<unsigned char>(input[b]))) ++b;
  while (e > b && std::isspace(static_cast<unsigned char>(input[e - 1]))) --e;
  return std::string(input.substr(b, e - b));
}

inline void TruncateUTF8ToByteSize(const std::string& input, size_t byte_size, std::string* output) {
  if (input.size() <= byte_size) { *output = input; return; }
  size_t n = byte_size;
  while (n > 0 && (static_cast<unsigned char>(input[n]) & 0xC0) == 0x80) --n;
  *output = input.substr(0, n);
}

enum WhitespaceHandling { KEEP_WHITESPACE, TRIM_WHITESPACE };
enum SplitResult { SPLIT_WANT_ALL, SPLIT_WANT_NONEMPTY };

inline std::vector<std::string> SplitString(std::string_view input, std::string_view seps, WhitespaceHandling, SplitResult res) {
  std::vector<std::string> out;
  size_t start = 0;
  while (start <= input.size()) {
    size_t pos = input.find_first_of(seps, start);
    if (pos == std::string_view::npos) pos = input.size();
    std::string piece = TrimWhitespaceASCII(input.substr(start, pos - start), TRIM_ALL);
    if (res == SPLIT_WANT_ALL || !piece.empty()) out.push_back(std::move(piece));
    if (pos == input.size()) break;
    start = pos + 1;
  }
  return out;
}

inline std::string StringPrintf(const char* fmt, ...) {
  char buf[512];
  va_list ap;
  va_start(ap, fmt);
  std::vsnprintf(buf, sizeof(buf), fmt, ap);
  va_end(ap);
  return std::string(buf);
}

inline uint32_t PersistentHash(std::string_view s) {
  uint32_t h = 2166136261u;
  for (unsigned char c : s) { h ^= c; h *= 16777619u; }
  return h;
}

}
