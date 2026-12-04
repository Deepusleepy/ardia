// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_TOKEN_COMMAND_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_TOKEN_COMMAND_H_

#include <string_view>

#include "base/values.h"

namespace ardia {

bool CommandForwardsVerbatim(std::string_view message,
                             const base::DictValue& command);

}

#endif
