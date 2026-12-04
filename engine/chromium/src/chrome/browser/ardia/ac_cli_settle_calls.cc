// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_settle_internal.h"

#include <optional>
#include <utility>

#include "chrome/browser/ardia/ac_cli_ops.h"
#include "content/public/browser/web_contents.h"

namespace ardia {
namespace {

constexpr char kIdleScript[] =
    "new Promise(r=>requestIdleCallback(d=>r(d.didTimeout),{timeout:1000}))";

}

base::DictValue SettleAutoAttachParams() {
  return base::DictValue()
      .Set("autoAttach", true)
      .Set("waitForDebuggerOnStart", false)
      .Set("flatten", true);
}

base::DictValue SettleWorldParams(const std::string& frame_token) {
  return base::DictValue()
      .Set("frameId", frame_token)
      .Set("worldName", "ardia-settle")
      .Set("grantUniveralAccess", false);
}

base::DictValue SettleIdleEvalParams(int context) {
  return base::DictValue()
      .Set("expression", kIdleScript)
      .Set("contextId", context)
      .Set("awaitPromise", true)
      .Set("returnByValue", true)
      .Set("silent", true);
}

int CountSettleInflight(const std::map<std::string, base::TimeTicks>& inflight,
                        base::TimeDelta long_request,
                        int* long_lived,
                        std::optional<base::TimeTicks>* next_expiry) {
  const base::TimeTicks now = base::TimeTicks::Now();
  int counted = 0;
  *long_lived = 0;
  for (const auto& [key, since] : inflight) {
    if (now - since >= long_request) {
      ++*long_lived;
    } else {
      ++counted;
      if (next_expiry) {
        const base::TimeTicks expiry = since + long_request;
        if (!*next_expiry || expiry < **next_expiry) {
          *next_expiry = expiry;
        }
      }
    }
  }
  return counted;
}

base::DictValue BuildSettleDict(const SettleSummary& summary) {
  base::DictValue out;
  out.Set("settled", summary.settled);
  out.Set("waitedMs", static_cast<double>(summary.waited_ms));
  if (!summary.settled) {
    out.Set("timedOut", true);
    if (summary.waiting_on) {
      out.Set("waitingOn", summary.waiting_on);
    }
  }
  out.Set("navigations", base::DictValue()
                             .Set("pending", summary.pending_navigations)
                             .Set("seen", summary.navigations_seen));
  out.Set("network",
          base::DictValue()
              .Set("inflight", summary.inflight)
              .Set("longLived", summary.long_lived)
              .Set("seen", summary.requests_seen)
              .Set("tracked", summary.network_tracked)
              .Set("eventsDropped",
                   static_cast<double>(summary.events_dropped)));
  out.Set("idle", summary.idle);
  out.Set("frame", summary.frame);
  out.Set("loops", summary.loops);
  if (summary.quiet_at_ms) {
    out.Set("quietAtMs", static_cast<double>(*summary.quiet_at_ms));
  }
  out.Set("idleMs", static_cast<double>(summary.idle_ms));
  out.Set("frameMs", static_cast<double>(summary.frame_ms));
  return out;
}

}

AC_ARGS_CALL(ac_cli_wait_settled) {
  ardia::Reply out = call.TakeReply();
  std::optional<int> tab = call.args().FindInt("tab");
  content::WebContents* contents = tab ? ardia::TabWithId(*tab) : nullptr;
  if (!contents || contents->IsBeingDestroyed()) {
    return out.Error("no such tab");
  }
  ardia::SettleArgs args;
  args.owner = call.String("owner");
  if (!args.owner.empty() && !ardia::ValidCliOwner(args.owner)) {
    return out.Error("bad owner");
  }
  const auto read_ms = [&](const char* key, int low, int high,
                           base::TimeDelta* into) {
    std::optional<int> ms = call.args().FindInt(key);
    if (!ms) {
      return true;
    }
    if (*ms < low || *ms > high) {
      return false;
    }
    *into = base::Milliseconds(*ms);
    return true;
  };
  if (!read_ms("timeoutMs", 100, 60000, &args.timeout) ||
      !read_ms("quietMs", 0, 5000, &args.quiet) ||
      !read_ms("longRequestMs", 500, 60000, &args.long_request)) {
    return out.Error(
        "timeoutMs must be 100 to 60000, quietMs 0 to 5000 and longRequestMs "
        "500 to 60000");
  }
  if (std::optional<int> inflight = call.args().FindInt("maxInflight")) {
    if (*inflight < 0 || *inflight > 16) {
      return out.Error("maxInflight must be 0 to 16");
    }
    args.max_inflight = *inflight;
  }
  args.idle = call.Bool("idle", true);
  args.frame = call.Bool("frame", true);
  ardia::StartSettleOp(contents, std::move(args), std::move(out));
}
