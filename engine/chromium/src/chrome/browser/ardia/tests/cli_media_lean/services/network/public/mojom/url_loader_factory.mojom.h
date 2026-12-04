#pragma once
#include <cstdint>
#include <memory>
#include <set>
#include <utility>
#include <vector>
#include "base/functional/callback.h"
#include "url/gurl.h"

namespace net {
inline constexpr int ERR_BLOCKED_BY_CLIENT = -20;
struct MutableNetworkTrafficAnnotationTag {};
}

namespace mojo {

template <typename T>
struct PendingReceiver {
  std::shared_ptr<T*> bound = std::make_shared<T*>(nullptr);
};

template <typename T>
struct PendingRemote {
  T* target = nullptr;
};

template <typename T>
class Remote {
 public:
  Remote() = default;
  explicit Remote(PendingRemote<T> remote) : target_(remote.target) {}
  void Bind(PendingRemote<T> remote) { target_ = remote.target; }
  void set_disconnect_handler(base::OnceClosure handler) {
    disconnect_ = std::move(handler);
  }
  T* operator->() const { return target_; }

 private:
  T* target_ = nullptr;
  base::OnceClosure disconnect_;
};

}

namespace base {
struct SelfDeletingPassKey {};
}

namespace network {

struct URLLoaderCompletionStatus {
  explicit URLLoaderCompletionStatus(int code) : error_code(code) {}
  int error_code = 0;
};

namespace mojom {

enum class RequestDestination {
  kEmpty,
  kDocument,
  kImage,
  kFont,
  kAudio,
  kVideo,
  kTrack,
  kScript,
  kStyle,
};

class URLLoader {};

class URLLoaderClient {
 public:
  std::vector<int> completions;
  void OnComplete(const URLLoaderCompletionStatus& status) {
    completions.push_back(status.error_code);
  }
};

}

struct ResourceRequest {
  GURL url;
  mojom::RequestDestination destination = mojom::RequestDestination::kEmpty;
};

namespace mojom {

class URLLoaderFactory {
 public:
  virtual ~URLLoaderFactory() = default;
  virtual void CreateLoaderAndStart(
      mojo::PendingReceiver<URLLoader> loader_receiver,
      int32_t request_id,
      uint32_t options,
      const ResourceRequest& request,
      mojo::PendingRemote<URLLoaderClient> client,
      const net::MutableNetworkTrafficAnnotationTag& traffic_annotation) = 0;
};

}

class SelfDeletingURLLoaderFactory : public mojom::URLLoaderFactory {
 public:
  static std::set<SelfDeletingURLLoaderFactory*>& Live() {
    static std::set<SelfDeletingURLLoaderFactory*> live;
    return live;
  }
  static void DestroyAll() {
    while (!Live().empty()) {
      (*Live().begin())->DisconnectReceiversAndDestroy();
    }
  }

 protected:
  SelfDeletingURLLoaderFactory(
      mojo::PendingReceiver<mojom::URLLoaderFactory> receiver,
      base::SelfDeletingPassKey) {
    *receiver.bound = this;
    Live().insert(this);
  }
  ~SelfDeletingURLLoaderFactory() override { Live().erase(this); }
  void DisconnectReceiversAndDestroy() { delete this; }
};

class URLLoaderFactoryBuilder {
 public:
  mojom::URLLoaderFactory* target = nullptr;
  std::vector<std::shared_ptr<mojom::URLLoaderFactory*>> appended;
  std::pair<mojo::PendingReceiver<mojom::URLLoaderFactory>,
            mojo::PendingRemote<mojom::URLLoaderFactory>>
  Append() {
    mojo::PendingReceiver<mojom::URLLoaderFactory> receiver;
    appended.push_back(receiver.bound);
    return {receiver, mojo::PendingRemote<mojom::URLLoaderFactory>{target}};
  }
};

}

namespace base {
template <typename T, typename... Args>
T* MakeSelfDeleting(Args&&... args) {
  return new T(std::forward<Args>(args)..., SelfDeletingPassKey{});
}
}
