// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_LEAN_MODE_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_LEAN_MODE_H_

#include <string>

#include "base/functional/callback_helpers.h"
#include "base/types/expected.h"
#include "base/values.h"

namespace content {
class RenderFrameHost;
class WebContents;
}

namespace network {
class URLLoaderFactoryBuilder;
}

namespace ardia {

struct LeanModeOutcome {
  LeanModeOutcome();
  LeanModeOutcome(bool enabled, base::ScopedClosureRunner lease);
  LeanModeOutcome(LeanModeOutcome&&);
  LeanModeOutcome& operator=(LeanModeOutcome&&);
  ~LeanModeOutcome();

  bool enabled = false;
  base::ScopedClosureRunner lease;
};

bool IsLeanModeEnabled(content::WebContents* contents);

bool LeanModeBlocksRequestsFrom(content::RenderFrameHost* frame);

void MaybeProxyLeanURLLoaderFactory(
    content::RenderFrameHost* frame,
    network::URLLoaderFactoryBuilder& factory_builder);

base::expected<LeanModeOutcome, std::string> RunSetLeanMode(
    const base::DictValue& params,
    content::WebContents* contents);

}

#endif
