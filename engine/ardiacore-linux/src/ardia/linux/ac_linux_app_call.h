#ifndef ARDIA_LINUX_AC_LINUX_APP_CALL_H_
#define ARDIA_LINUX_AC_LINUX_APP_CALL_H_

#include <utility>

#if defined(__clang__)
#define ARDIA_CALL_INTO_APP_SKIPS_CFI [[gnu::noinline, clang::no_sanitize("cfi-icall")]]
#else
#define ARDIA_CALL_INTO_APP_SKIPS_CFI [[gnu::noinline]]
#endif

namespace ardiacore {

template <typename Function, typename... Args>
ARDIA_CALL_INTO_APP_SKIPS_CFI decltype(auto) CallIntoApp(Function function,
                                                         Args&&... args) {
  return function(std::forward<Args>(args)...);
}

}

#endif
