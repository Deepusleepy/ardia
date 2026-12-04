// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_SETTLE_INTERNAL_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_SETTLE_INTERNAL_H_

#include <cstdint>
#include <map>
#include <optional>
#include <string>

#include "base/time/time.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_engine.h"

namespace content {
class WebContents;
}

namespace ardia {

struct SettleArgs {
  std::string owner;
  base::TimeDelta timeout = base::Seconds(10);
  base::TimeDelta quiet = base::Milliseconds(500);
  base::TimeDelta long_request = base::Seconds(10);
  int max_inflight = 0;
  bool idle = true;
  bool frame = true;
};

struct SettleSummary {
  bool settled = false;
  int64_t waited_ms = 0;
  const char* waiting_on = nullptr;
  int pending_navigations = 0;
  int navigations_seen = 0;
  int inflight = 0;
  int long_lived = 0;
  int requests_seen = 0;
  bool network_tracked = true;
  uint64_t events_dropped = 0;
  std::string idle;
  std::string frame;
  int loops = 0;
  std::optional<int64_t> quiet_at_ms;
  int64_t idle_ms = 0;
  int64_t frame_ms = 0;
};

base::DictValue SettleAutoAttachParams();
base::DictValue SettleWorldParams(const std::string& frame_token);
base::DictValue SettleIdleEvalParams(int context);
int CountSettleInflight(const std::map<std::string, base::TimeTicks>& inflight,
                        base::TimeDelta long_request,
                        int* long_lived,
                        std::optional<base::TimeTicks>* next_expiry = nullptr);
base::DictValue BuildSettleDict(const SettleSummary& summary);
void StartSettleOp(content::WebContents* contents, SettleArgs args, Reply out);

}

#endif
