// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_PAGE_SIGNALS_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_PAGE_SIGNALS_H_

#include <cstdint>
#include <string>
#include <string_view>

#include "base/functional/callback.h"
#include "base/functional/callback_helpers.h"
#include "base/types/expected.h"
#include "base/values.h"

namespace content {
class RenderFrameHost;
class WebContents;
}

namespace ardia {

using PageSignalReply =
    base::OnceCallback<void(base::expected<base::DictValue, std::string>)>;

void SetDocumentPageScriptId(content::RenderFrameHost* frame,
                             int32_t script_id);

bool IsPageSignalMethod(std::string_view method);

base::ScopedClosureRunner RunPageSignal(std::string_view method,
                                        const base::DictValue& params,
                                        content::WebContents* contents,
                                        PageSignalReply reply);

base::DictValue PageSignalTotals();

}

#endif
