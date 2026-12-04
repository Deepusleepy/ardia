#pragma once
#include <cstdio>
#include <optional>
#include <string>
#include "base/values.h"

namespace base {

class JSONWriter {
 public:
  static bool Write(const Value& node, std::string* json) {
    json->clear();
    return Build(node, json);
  }
  static bool Write(const DictValue& node, std::string* json) {
    json->clear();
    return BuildDict(node, json);
  }

 private:
  static void Escape(const std::string& text, std::string* json) {
    json->push_back('"');
    for (unsigned char c : text) {
      if (c == '"' || c == '\\') {
        json->push_back('\\');
        json->push_back(static_cast<char>(c));
      } else if (c < 32) {
        char buf[8];
        std::snprintf(buf, sizeof(buf), "\\u%04X", c);
        json->append(buf);
      } else {
        json->push_back(static_cast<char>(c));
      }
    }
    json->push_back('"');
  }

  static bool BuildDict(const DictValue& dict, std::string* json) {
    json->push_back('{');
    bool first = true;
    for (const auto& [k, v] : dict) {
      if (!first) json->push_back(',');
      first = false;
      Escape(k, json);
      json->push_back(':');
      Build(v, json);
    }
    json->push_back('}');
    return true;
  }

  static bool Build(const Value& node, std::string* json) {
    switch (node.type()) {
      case Value::Type::NONE: json->append("null"); return true;
      case Value::Type::BOOLEAN: json->append(node.GetBool() ? "true" : "false"); return true;
      case Value::Type::INTEGER: json->append(std::to_string(node.GetInt())); return true;
      case Value::Type::DOUBLE: json->append(std::to_string(node.GetDouble())); return true;
      case Value::Type::STRING: Escape(node.GetString(), json); return true;
      case Value::Type::DICT: return BuildDict(node.GetDict(), json);
      case Value::Type::LIST: {
        json->push_back('[');
        bool first = true;
        for (const Value& child : node.GetList()) {
          if (!first) json->push_back(',');
          first = false;
          Build(child, json);
        }
        json->push_back(']');
        return true;
      }
      default: return false;
    }
  }
};

inline std::optional<std::string> WriteJson(const DictValue& value) {
  std::string out;
  if (!JSONWriter::Write(value, &out)) return std::nullopt;
  return out;
}

inline std::optional<std::string> WriteJson(const Value& value) {
  std::string out;
  if (!JSONWriter::Write(value, &out)) return std::nullopt;
  return out;
}

}
