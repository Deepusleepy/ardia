#pragma once
#include <algorithm>
#include <vector>
#include "base/functional/callback.h"
#include "base/time/time.h"

namespace base {

class OneShotTimer {
 public:
  struct Scheduled {
    TimeTicks at;
    OnceClosure cb;
    OneShotTimer* owner;
  };
  static std::vector<Scheduled>& Queue() {
    static std::vector<Scheduled> q;
    return q;
  }
  static void AdvanceAndRun(TimeDelta delta) {
    TimeTicks target = TimeTicks::Now() + delta;
    for (;;) {
      size_t best = Queue().size();
      for (size_t i = 0; i < Queue().size(); ++i) {
        if (Queue()[i].at <= target && (best == Queue().size() || Queue()[i].at < Queue()[best].at)) {
          best = i;
        }
      }
      if (best == Queue().size()) break;
      Scheduled item = std::move(Queue()[best]);
      Queue().erase(Queue().begin() + static_cast<ptrdiff_t>(best));
      if (item.at > TimeTicks::Now()) TimeTicks::Advance(item.at - TimeTicks::Now());
      item.owner->running_ = false;
      std::move(item.cb).Run();
    }
    if (target > TimeTicks::Now()) TimeTicks::Advance(target - TimeTicks::Now());
  }
  static void ClearAll() { Queue().clear(); }

  ~OneShotTimer() { Stop(); }
  void Start(Location, TimeDelta delay, OnceClosure cb) {
    Stop();
    running_ = true;
    last_delay_ = delay;
    ++starts_;
    Queue().push_back({TimeTicks::Now() + delay, std::move(cb), this});
  }
  void Stop() {
    running_ = false;
    std::erase_if(Queue(), [this](const Scheduled& s) { return s.owner == this; });
  }
  bool IsRunning() const { return running_; }
  TimeDelta last_delay() const { return last_delay_; }
  int starts() const { return starts_; }

 private:
  bool running_ = false;
  TimeDelta last_delay_;
  int starts_ = 0;
};

class RepeatingTimer {};

}
