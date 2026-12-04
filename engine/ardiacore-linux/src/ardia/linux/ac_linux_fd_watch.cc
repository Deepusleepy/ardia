#include "ardia/linux/ac_linux_fd_watch.h"

#include <utility>

#include "ardia/linux/ac_linux_app_core.h"
#include "ardia/linux/ac_linux_app_call.h"

#if defined(USE_GLIB)
#include <glib.h>
#else
#include <poll.h>

#include <cerrno>

#include "base/functional/bind.h"
#include "base/location.h"
#include "base/memory/weak_ptr.h"
#include "base/message_loop/message_pump_for_ui.h"
#include "base/task/current_thread.h"
#include "base/task/single_thread_task_runner.h"
#endif

namespace ardiacore::linux_app {

#if defined(USE_GLIB)

namespace {

constexpr int kFdWatchPriority = G_PRIORITY_DEFAULT_IDLE - 10;

struct FdWatchSource {
  GSource source;
  GPollFD poll_fd;
  int32_t fd;
  uint32_t interest;
  ArdiaEngineFdReady ready;
  void* context;
  bool active;
};

gboolean PrepareFdSource(GSource*, gint* timeout) {
  *timeout = -1;
  return FALSE;
}

gboolean CheckFdSource(GSource* base_source) {
  auto* source = reinterpret_cast<FdWatchSource*>(base_source);
  if (!source->active) {
    return FALSE;
  }
  const gushort revents = source->poll_fd.revents;
  return (revents & (G_IO_IN | G_IO_OUT | G_IO_HUP | G_IO_ERR | G_IO_NVAL)) != 0
             ? TRUE
             : FALSE;
}

gboolean DispatchFdSource(GSource* base_source, GSourceFunc, gpointer) {
  auto* source = reinterpret_cast<FdWatchSource*>(base_source);
  if (!source->active || !source->ready) {
    return G_SOURCE_REMOVE;
  }
  const gushort revents = source->poll_fd.revents;
  const uint32_t ready_bits = ReadyBitsFromPollEvents(
      source->interest, (revents & G_IO_IN) != 0, (revents & G_IO_OUT) != 0,
      (revents & (G_IO_HUP | G_IO_ERR | G_IO_NVAL)) != 0);
  if (ready_bits != 0) {
    ArdiaEngineFdReady callback = source->ready;
    void* context = source->context;
    const int32_t fd = source->fd;
    CallIntoApp(callback, context, fd, ready_bits);
  }
  return source->active ? G_SOURCE_CONTINUE : G_SOURCE_REMOVE;
}

void FinalizeFdSource(GSource* base_source) {
  auto* source = reinterpret_cast<FdWatchSource*>(base_source);
  source->active = false;
  source->ready = nullptr;
  source->context = nullptr;
}

GSourceFuncs& FdSourceFuncs() {
  static GSourceFuncs funcs = {
      &PrepareFdSource,
      &CheckFdSource,
      &DispatchFdSource,
      &FinalizeFdSource,
      nullptr,
      nullptr,
  };
  return funcs;
}

}

struct LinuxFdWatchRegistry::Entry {
  FdWatchSource* source = nullptr;

  ~Entry() {
    if (!source) {
      return;
    }
    source->active = false;
    source->ready = nullptr;
    source->context = nullptr;
    g_source_destroy(&source->source);
    g_source_unref(&source->source);
    source = nullptr;
  }
};

LinuxFdWatchRegistry::LinuxFdWatchRegistry() = default;

LinuxFdWatchRegistry::~LinuxFdWatchRegistry() {
  StopAll();
}

uint64_t LinuxFdWatchRegistry::Watch(int32_t fd,
                                     uint32_t interest,
                                     ArdiaEngineFdReady ready,
                                     void* context) {
  if (!ValidFdWatchArgs(fd, interest, ready)) {
    return 0;
  }
  GMainContext* main_context = g_main_context_get_thread_default();
  if (!main_context) {
    main_context = g_main_context_default();
  }
  if (!main_context) {
    return 0;
  }
  auto* raw_source = reinterpret_cast<FdWatchSource*>(
      g_source_new(&FdSourceFuncs(), sizeof(FdWatchSource)));
  if (!raw_source) {
    return 0;
  }
  raw_source->poll_fd.fd = fd;
  raw_source->poll_fd.events =
      static_cast<gushort>(((interest & ARDIA_ENGINE_FD_READABLE) ? G_IO_IN : 0) |
                           ((interest & ARDIA_ENGINE_FD_WRITABLE) ? G_IO_OUT : 0));
  raw_source->poll_fd.revents = 0;
  raw_source->fd = fd;
  raw_source->interest = interest;
  raw_source->ready = ready;
  raw_source->context = context;
  raw_source->active = true;

  g_source_add_poll(&raw_source->source, &raw_source->poll_fd);
  g_source_set_priority(&raw_source->source, kFdWatchPriority);
  g_source_set_can_recurse(&raw_source->source, FALSE);
  if (g_source_attach(&raw_source->source, main_context) == 0) {
    g_source_unref(&raw_source->source);
    return 0;
  }

  const uint64_t id = ++next_id_;
  auto entry = std::make_unique<Entry>();
  entry->source = raw_source;
  entries_.emplace(id, std::move(entry));
  return id;
}

void LinuxFdWatchRegistry::Unwatch(uint64_t watch_id) {
  auto found = entries_.find(watch_id);
  if (found == entries_.end()) {
    return;
  }
  std::unique_ptr<Entry> entry = std::move(found->second);
  entries_.erase(found);
}

void LinuxFdWatchRegistry::StopAll() {
  std::map<uint64_t, std::unique_ptr<Entry>> active = std::move(entries_);
  entries_.clear();
}

size_t LinuxFdWatchRegistry::Count() const {
  return entries_.size();
}

#else

struct LinuxFdWatchRegistry::Entry : public base::MessagePumpForUI::FdWatcher {
  Entry(int32_t fd, uint32_t interest, ArdiaEngineFdReady ready, void* context)
      : controller(FROM_HERE),
        fd(fd),
        interest(interest),
        ready(ready),
        context(context) {}

  ~Entry() override {
    ready = nullptr;
    context = nullptr;
    controller.StopWatchingFileDescriptor();
  }

  uint32_t PollReadyBits(int ready_fd, uint32_t fallback_bit) const {
    struct pollfd pfd = {};
    pfd.fd = ready_fd;
    pfd.events = static_cast<short>(
        ((interest & ARDIA_ENGINE_FD_READABLE) ? POLLIN : 0) |
        ((interest & ARDIA_ENGINE_FD_WRITABLE) ? POLLOUT : 0));
    int polled = -1;
    do {
      polled = ::poll(&pfd, 1, 0);
    } while (polled < 0 && errno == EINTR);
    if (polled <= 0) {
      return fallback_bit;
    }
    const uint32_t bits = ReadyBitsFromPollEvents(
        interest, (pfd.revents & POLLIN) != 0, (pfd.revents & POLLOUT) != 0,
        (pfd.revents & (POLLHUP | POLLERR | POLLNVAL)) != 0);
    return bits != 0 ? bits : fallback_bit;
  }

  void ClearSuppressedRead() { suppress_immediate_read_ = false; }

  void OnFileCanReadWithoutBlocking(int ready_fd) override {
    if (!ready) {
      return;
    }
    if (suppress_immediate_read_) {
      suppress_immediate_read_ = false;
      return;
    }
    const uint32_t bits = PollReadyBits(ready_fd, ARDIA_ENGINE_FD_READABLE);
    ArdiaEngineFdReady callback = ready;
    void* ctx = context;
    CallIntoApp(callback, ctx, ready_fd, bits);
  }

  void OnFileCanWriteWithoutBlocking(int ready_fd) override {
    if (!ready) {
      return;
    }
    const uint32_t bits = PollReadyBits(ready_fd, ARDIA_ENGINE_FD_WRITABLE);
    if ((interest & ARDIA_ENGINE_FD_READABLE) != 0 &&
        (bits & ARDIA_ENGINE_FD_READABLE) != 0) {
      suppress_immediate_read_ = true;
      if (base::SingleThreadTaskRunner::HasCurrentDefault()) {
        base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
            FROM_HERE, base::BindOnce(&Entry::ClearSuppressedRead,
                                      weak_factory_.GetWeakPtr()));
      }
    }
    ArdiaEngineFdReady callback = ready;
    void* ctx = context;
    CallIntoApp(callback, ctx, ready_fd, bits);
  }

  base::MessagePumpForUI::FdWatchController controller;
  int32_t fd;
  uint32_t interest;
  ArdiaEngineFdReady ready;
  void* context;
  bool suppress_immediate_read_ = false;
  base::WeakPtrFactory<Entry> weak_factory_{this};
};

LinuxFdWatchRegistry::LinuxFdWatchRegistry() = default;

LinuxFdWatchRegistry::~LinuxFdWatchRegistry() {
  StopAll();
}

uint64_t LinuxFdWatchRegistry::Watch(int32_t fd,
                                     uint32_t interest,
                                     ArdiaEngineFdReady ready,
                                     void* context) {
  if (!ValidFdWatchArgs(fd, interest, ready) || !base::CurrentUIThread::IsSet()) {
    return 0;
  }
  base::MessagePumpForUI::Mode mode = base::MessagePumpForUI::WATCH_READ;
  if ((interest & ARDIA_ENGINE_FD_READABLE) &&
      (interest & ARDIA_ENGINE_FD_WRITABLE)) {
    mode = base::MessagePumpForUI::WATCH_READ_WRITE;
  } else if (interest & ARDIA_ENGINE_FD_WRITABLE) {
    mode = base::MessagePumpForUI::WATCH_WRITE;
  }
  auto entry = std::make_unique<Entry>(fd, interest, ready, context);
  if (!base::CurrentUIThread::Get()->WatchFileDescriptor(
          fd, true, mode, &entry->controller, entry.get())) {
    return 0;
  }
  const uint64_t id = ++next_id_;
  entries_.emplace(id, std::move(entry));
  return id;
}

void LinuxFdWatchRegistry::Unwatch(uint64_t watch_id) {
  auto found = entries_.find(watch_id);
  if (found == entries_.end()) {
    return;
  }
  std::unique_ptr<Entry> entry = std::move(found->second);
  entries_.erase(found);
}

void LinuxFdWatchRegistry::StopAll() {
  std::map<uint64_t, std::unique_ptr<Entry>> active = std::move(entries_);
  entries_.clear();
}

size_t LinuxFdWatchRegistry::Count() const {
  return entries_.size();
}

#endif

}
