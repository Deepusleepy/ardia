// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_HIT_TESTER_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_HIT_TESTER_H_

#include <cstdint>
#include <map>
#include <string>
#include <vector>

#include "base/functional/callback.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "chrome/browser/ardia/ac_cli_cdp.h"
#include "chrome/browser/ardia/ac_cli_page_model.h"
#include "ui/gfx/geometry/point_f.h"
#include "ui/gfx/geometry/vector2d_f.h"

namespace ardia {

class FrameHitTester {
 public:
  using HitDone = base::OnceCallback<void(int)>;

  FrameHitTester();
  FrameHitTester(const FrameHitTester&) = delete;
  FrameHitTester& operator=(const FrameHitTester&) = delete;
  ~FrameHitTester();

  void Use(CdpSession* probe, const PageModel* model);
  void ForgetScroll();
  void SeedScroll(const std::string& session, gfx::Vector2dF scroll);
  void HitAt(gfx::PointF global, HitDone done);

 private:
  struct PendingHit {
    int frame = 0;
    gfx::PointF global;
    int depth = 0;
    HitDone done;
  };

  void HitIn(int frame, gfx::PointF global, int depth, HitDone done);
  void GotMetrics(uint64_t generation, std::string session, CdpResult result);
  void Locate(int frame,
              gfx::PointF global,
              int depth,
              gfx::Vector2dF scroll,
              HitDone done);
  void Located(uint64_t generation,
               int frame,
               gfx::PointF global,
               int depth,
               HitDone done,
               CdpResult result);

  raw_ptr<CdpSession> probe_ = nullptr;
  raw_ptr<const PageModel> model_ = nullptr;
  uint64_t generation_ = 0;
  std::map<std::string, gfx::Vector2dF> scrolls_;
  std::map<std::string, std::vector<PendingHit>> pending_metrics_;
  base::WeakPtrFactory<FrameHitTester> weak_factory_{this};
};

}

#endif
