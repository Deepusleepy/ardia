#pragma once
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>
#include "base/functional/callback.h"
#include "base/time/time.h"
#include "base/types/expected.h"
#include "base/values.h"

namespace content {
class WebContents;
}

namespace ardia {

using CdpResult = base::expected<base::DictValue, std::string>;
using CdpDone = base::OnceCallback<void(CdpResult)>;
using CdpEventSink = base::RepeatingCallback<
    void(const std::string&, base::DictValue, const std::string&, size_t)>;

struct CdpAccess {
  bool local_files = false;
  size_t max_event_bytes = 16 * 1024 * 1024;
  size_t max_reply_bytes = 256 * 1024 * 1024;
};

inline constexpr base::TimeDelta kCdpStepDeadline = base::Seconds(10);

class CdpSession {
 public:
  static std::vector<std::string>& Forwarded() {
    static std::vector<std::string> forwarded;
    return forwarded;
  }
  static std::unique_ptr<CdpSession> Attach(content::WebContents*,
                                            CdpAccess,
                                            std::string*) {
    return std::make_unique<CdpSession>();
  }
  void Send(std::string_view method,
            base::DictValue,
            CdpDone done,
            std::string_view = {},
            std::optional<base::TimeDelta> = kCdpStepDeadline) {
    Forwarded().emplace_back(method);
    std::move(done).Run(base::DictValue().Set("data", std::string("uncapped")));
  }
  void SetEventSink(CdpEventSink) {}
  void SetClosedCallback(base::OnceCallback<void(std::string)>) {}
  uint64_t TakeDroppedEvents() { return 0; }
};

}
