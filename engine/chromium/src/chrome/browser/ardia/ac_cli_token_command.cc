// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_token_command.h"

#include <cstddef>
#include <cstdint>
#include <optional>
#include <string_view>

#include "base/values.h"

namespace ardia {

namespace {

constexpr int kMaxMatchDepth = 64;
constexpr uint8_t kParamsBit = 4;

class JsonScanner {
 public:
  explicit JsonScanner(std::string_view text) : text_(text) {}

  bool Take(char c) {
    SkipSpace();
    if (pos_ < text_.size() && text_[pos_] == c) {
      ++pos_;
      return true;
    }
    return false;
  }

  bool AtEnd() {
    SkipSpace();
    return pos_ == text_.size();
  }

  std::optional<std::string_view> UnescapedString() {
    SkipSpace();
    const size_t start = pos_ + 1;
    bool escaped = false;
    if (!SkipString(&escaped) || escaped) {
      return std::nullopt;
    }
    return text_.substr(start, pos_ - 1 - start);
  }

  bool MatchesParsedValue(const base::Value& value, int depth) {
    if (depth > kMaxMatchDepth) {
      return false;
    }
    switch (value.type()) {
      case base::Value::Type::DICT:
        return MatchesDict(value.GetDict(), depth);
      case base::Value::Type::LIST:
        return MatchesList(value.GetList(), depth);
      default:
        return SkipScalar();
    }
  }

 private:
  static bool IsSpace(char c) {
    return c == ' ' || c == '\t' || c == '\r' || c == '\n';
  }

  static bool IsDelimiter(char c) {
    return IsSpace(c) || c == ',' || c == '}' || c == ']' || c == ':' ||
           c == '{' || c == '[' || c == '"';
  }

  void SkipSpace() {
    while (pos_ < text_.size() && IsSpace(text_[pos_])) {
      ++pos_;
    }
  }

  bool SkipString(bool* escaped) {
    if (pos_ >= text_.size() || text_[pos_] != '"') {
      return false;
    }
    ++pos_;
    while (pos_ < text_.size()) {
      const char c = text_[pos_];
      if (c == '\\') {
        if (escaped) {
          *escaped = true;
        }
        pos_ += 2;
        continue;
      }
      ++pos_;
      if (c == '"') {
        return true;
      }
    }
    return false;
  }

  bool MatchesDict(const base::DictValue& dict, int depth) {
    if (!Take('{')) {
      return false;
    }
    if (Take('}')) {
      return dict.size() == 0;
    }
    size_t keys = 0;
    do {
      const std::optional<std::string_view> key = UnescapedString();
      const base::Value* child = key ? dict.Find(*key) : nullptr;
      if (!child || !Take(':') || !MatchesParsedValue(*child, depth + 1)) {
        return false;
      }
      ++keys;
    } while (Take(','));
    return Take('}') && keys == dict.size();
  }

  bool MatchesList(const base::ListValue& list, int depth) {
    if (!Take('[')) {
      return false;
    }
    if (Take(']')) {
      return list.size() == 0;
    }
    size_t items = 0;
    do {
      if (items >= list.size() ||
          !MatchesParsedValue(list[items], depth + 1)) {
        return false;
      }
      ++items;
    } while (Take(','));
    return Take(']') && items == list.size();
  }

  bool SkipScalar() {
    SkipSpace();
    if (pos_ >= text_.size()) {
      return false;
    }
    const char c = text_[pos_];
    if (c == '"') {
      return SkipString(nullptr);
    }
    if (c == '{' || c == '[') {
      return false;
    }
    const size_t start = pos_;
    while (pos_ < text_.size() && !IsDelimiter(text_[pos_])) {
      ++pos_;
    }
    return pos_ > start;
  }

  std::string_view text_;
  size_t pos_ = 0;
};

uint8_t TopLevelKeyBit(std::string_view key) {
  if (key == "id") {
    return 1;
  }
  if (key == "method") {
    return 2;
  }
  if (key == "params") {
    return kParamsBit;
  }
  if (key == "sessionId") {
    return 8;
  }
  return 0;
}

}

bool CommandForwardsVerbatim(std::string_view message,
                             const base::DictValue& command) {
  JsonScanner scan(message);
  if (!scan.Take('{')) {
    return false;
  }
  if (scan.Take('}')) {
    return scan.AtEnd();
  }
  uint8_t seen = 0;
  do {
    const std::optional<std::string_view> key = scan.UnescapedString();
    const uint8_t bit = key ? TopLevelKeyBit(*key) : 0;
    if (!bit || (seen & bit) || !scan.Take(':')) {
      return false;
    }
    seen |= bit;
    const base::Value* value = command.Find(*key);
    if (!value || (bit == kParamsBit && !value->is_dict()) ||
        !scan.MatchesParsedValue(*value, 1)) {
      return false;
    }
  } while (scan.Take(','));
  return scan.Take('}') && scan.AtEnd();
}

}
