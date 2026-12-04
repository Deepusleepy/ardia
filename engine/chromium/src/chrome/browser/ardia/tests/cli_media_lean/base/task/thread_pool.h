#pragma once
#include <utility>
#include "base/location.h"

namespace base {
enum class TaskPriority { USER_VISIBLE };
enum class TaskShutdownBehavior { SKIP_ON_SHUTDOWN };

struct TaskTraits {
  TaskPriority priority = TaskPriority::USER_VISIBLE;
  TaskShutdownBehavior shutdown = TaskShutdownBehavior::SKIP_ON_SHUTDOWN;
};

class ThreadPool {
 public:
  template <typename Task, typename Reply>
  static void PostTaskAndReplyWithResult(const Location&,
                                         const TaskTraits&,
                                         Task&& task,
                                         Reply&& reply) {
    auto res = std::forward<Task>(task)();
    std::forward<Reply>(reply)(std::move(res));
  }
};
}
