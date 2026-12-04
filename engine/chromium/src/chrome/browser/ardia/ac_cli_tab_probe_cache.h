// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_TAB_PROBE_CACHE_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_TAB_PROBE_CACHE_H_

#include <map>
#include <memory>
#include <string>

#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_cdp.h"

namespace content {
class WebContents;
}

namespace ardia {

struct TabProbeTargets {
  std::map<std::string, std::string> children;
  std::map<std::string, std::string> parents;
};

struct LeasedProbe {
  std::unique_ptr<CdpSession> probe;
  TabProbeTargets targets;
};

base::DictValue TabProbeAutoAttachParams();

bool HandleTabTargetEvent(CdpSession* probe,
                          TabProbeTargets& targets,
                          const std::string& event_session_id,
                          const std::string& method,
                          const base::DictValue& params);

LeasedProbe TakePooledTabProbe(content::WebContents* contents);

void PutPooledTabProbe(content::WebContents* contents,
                       std::unique_ptr<CdpSession> probe,
                       TabProbeTargets targets);

}

#endif
