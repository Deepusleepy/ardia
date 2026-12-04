#pragma once
#include "base/functional/callback.h"

namespace blink::mojom::blink {

struct Widget {
  using ForceRedrawAndReportPresentationCallback = base::OnceCallback<void(bool)>;
};

}
