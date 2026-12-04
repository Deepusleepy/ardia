#pragma once
#include <string>
#include <utility>
#include "base/values.h"

class GURL {
 public:
  GURL() = default;
  explicit GURL(std::string spec) : spec_(std::move(spec)) {}
  const std::string& spec() const { return spec_; }
  bool SchemeIsHTTPOrHTTPS() const {
    return spec_.starts_with("http://") || spec_.starts_with("https://");
  }
 private:
  std::string spec_;
};

namespace content {
class RenderFrameHost;
class WebContents;
}

class ArdiaDevToolsTokenClient {
 public:
  virtual ~ArdiaDevToolsTokenClient() = default;
  virtual bool FilterCommand(std::string& message, std::string* reply) = 0;
  virtual bool FilterEvent(std::string& message) = 0;
  virtual bool ShouldClose() const = 0;
  virtual bool MayAttachToURL(const GURL& url, bool is_webui) = 0;
  virtual bool MayAttachToRenderFrameHost(content::RenderFrameHost* frame) = 0;
};

namespace ardiacore {
inline bool InAutomationWindow(content::WebContents*) { return false; }
}

namespace blink {
inline double ZoomLevelToZoomFactor(double) { return 1.0; }
}

class PrefChangeRegistrar {};

namespace ardia {

class Reply {
 public:
  std::function<void(base::DictValue)> on_ok;
  std::function<void(std::string)> on_err;
  void Send(base::DictValue v) { if (on_ok) on_ok(std::move(v)); }
  void Error(std::string e) { if (on_err) on_err(std::move(e)); }
};

class ArgsCall {
 public:
  base::DictValue args_;
  Reply reply_;
  const base::DictValue& args() const { return args_; }
  Reply TakeReply() { return std::move(reply_); }
  std::string String(std::string_view k) const {
    const std::string* s = args_.FindString(k);
    return s ? *s : std::string();
  }
  bool Bool(std::string_view k, bool fallback = false) const {
    return args_.FindBool(k).value_or(fallback);
  }
};

inline content::WebContents*& StubTab() {
  static content::WebContents* tab = nullptr;
  return tab;
}
inline content::WebContents* TabWithId(int) { return StubTab(); }

inline void Emit(const char*, content::WebContents*, base::DictValue) {}

}

#define AC_ARGS_CALL(name) void name(ardia::ArgsCall& call)
