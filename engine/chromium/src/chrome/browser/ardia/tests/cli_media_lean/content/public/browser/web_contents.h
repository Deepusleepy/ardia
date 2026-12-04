#pragma once
#include <algorithm>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <string>
#include <typeindex>
#include <vector>
#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "base/functional/callback.h"
#include "base/location.h"
#include "base/memory/scoped_refptr.h"
#include "base/task/sequenced_task_runner.h"
#include "base/termination_status.h"
#include "base/time/time.h"
#include "base/types/expected.h"
#include "third_party/blink/renderer/platform/widget/widget_base_presentation_reply.h"
#include "ui/gfx/presentation_feedback.h"
#include "ui/gfx/geometry/rect_f.h"
#include "ui/gfx/geometry/size.h"

class GURL;

namespace base {
struct UnguessableToken {
  std::string value;
  std::string ToString() const { return value; }
};
}

namespace content {

class RenderProcessHost {};
class WebContents;

struct GlobalRenderFrameHostId {
  uint64_t value = 0;
};

class RenderWidgetHost {
 public:
  bool auto_present = true;
  std::vector<base::OnceCallback<void(bool)>> presentations;
  int presentation_requests = 0;
  void ForceRedrawAndNotifyPresentation(base::OnceCallback<void(bool)> cb) {
    ++presentation_requests;
    if (auto_present) {
      base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
          FROM_HERE, base::BindOnce(&blink::ReportForcedRedrawPresentation,
                                    std::move(cb),
                                    gfx::PresentationFeedback::Presented()));
      return;
    }
    presentations.push_back(std::move(cb));
  }
};

class RenderFrameHost {
 public:
  enum class FrameIterationAction { kContinue, kSkipChildren, kStop };
  RenderFrameHost() : global_id_(++NextGlobalId()) { Live()[global_id_] = this; }
  ~RenderFrameHost() { Live().erase(global_id_); }
  RenderFrameHost(const RenderFrameHost&) = delete;
  RenderFrameHost& operator=(const RenderFrameHost&) = delete;
  static RenderFrameHost* FromID(GlobalRenderFrameHostId id) {
    auto it = Live().find(id.value);
    return it == Live().end() ? nullptr : it->second;
  }
  GlobalRenderFrameHostId GetGlobalId() const { return {global_id_}; }
  WebContents* contents = nullptr;
  std::string token;
  RenderFrameHost* parent = nullptr;
  bool live = true;
  bool cross_process = false;
  RenderProcessHost* process = nullptr;
  std::vector<RenderFrameHost*> children;
  std::vector<base::OnceCallback<void(bool)>> visual_callbacks;
  RenderWidgetHost widget;

  base::UnguessableToken GetDevToolsFrameToken() const { return {token}; }
  bool IsRenderFrameLive() const { return live; }
  RenderFrameHost* GetParentOrOuterDocument() const { return parent; }
  bool IsCrossProcessSubframe() const { return cross_process; }
  RenderProcessHost* GetProcess() const { return process; }
  RenderWidgetHost* GetRenderWidgetHost() { return &widget; }
  void InsertVisualStateCallback(base::OnceCallback<void(bool)> cb) {
    visual_callbacks.push_back(std::move(cb));
  }
  template <typename Fn>
  void ForEachRenderFrameHostWithAction(Fn&& fn) {
    FrameIterationAction act = fn(this);
    if (act != FrameIterationAction::kContinue) return;
    for (RenderFrameHost* child : children) {
      if (Visit(child, fn) == FrameIterationAction::kStop) return;
    }
  }
 private:
  static uint64_t& NextGlobalId() {
    static uint64_t next = 0;
    return next;
  }
  static std::map<uint64_t, RenderFrameHost*>& Live() {
    static std::map<uint64_t, RenderFrameHost*> live;
    return live;
  }
  uint64_t global_id_;
  template <typename Fn>
  static FrameIterationAction Visit(RenderFrameHost* node, Fn&& fn) {
    FrameIterationAction act = fn(node);
    if (act == FrameIterationAction::kStop) return act;
    if (act == FrameIterationAction::kSkipChildren) return FrameIterationAction::kContinue;
    for (RenderFrameHost* child : node->children) {
      if (Visit(child, fn) == FrameIterationAction::kStop) return FrameIterationAction::kStop;
    }
    return FrameIterationAction::kContinue;
  }
};

enum class Visibility { HIDDEN, OCCLUDED, VISIBLE };

enum class CopyFromSurfaceError {
  kNotImplemented,
  kFrameGone,
  kTimeout,
  kEmbeddingTokenChanged,
  kVizSentEmptyBitmap,
  kUnknownVizError,
  kUnknown,
};

struct StubBitmap {
  int w = 0;
  int h = 0;
  bool drawsNothing() const { return w <= 0 || h <= 0; }
  int width() const { return w; }
  int height() const { return h; }
};

struct CopyFromSurfaceSuccess {
  StubBitmap bitmap;
};

using CopyFromSurfaceResult =
    base::expected<CopyFromSurfaceSuccess, CopyFromSurfaceError>;

class RenderWidgetHostView {
 public:
  double dsf = 1.0;
  gfx::Rect view_bounds{0, 0, 1280, 720};
  std::vector<std::pair<gfx::Rect, gfx::Size>> copy_requests;
  std::function<CopyFromSurfaceResult(const gfx::Rect&, const gfx::Size&)>
      copy_handler;
  std::function<void(const gfx::Rect&,
                     const gfx::Size&,
                     base::OnceCallback<void(const CopyFromSurfaceResult&)>)>
      async_copy_handler;
  double GetDeviceScaleFactor() const { return dsf; }
  gfx::Rect GetViewBounds() const { return view_bounds; }
  void CopyFromSurface(
      const gfx::Rect& source,
      const gfx::Size& output,
      base::TimeDelta,
      base::OnceCallback<void(const CopyFromSurfaceResult&)> cb) {
    copy_requests.push_back({source, output});
    if (async_copy_handler) {
      async_copy_handler(source, output, std::move(cb));
    } else if (copy_handler) {
      std::move(cb).Run(copy_handler(source, output));
    } else {
      CopyFromSurfaceSuccess ok;
      ok.bitmap = {output.width(), output.height()};
      std::move(cb).Run(ok);
    }
  }
};

class NavigationHandle {
 public:
  int64_t id = 1;
  bool same_doc = false;
  bool committed = true;
  bool primary_main = true;
  RenderFrameHost* frame = nullptr;
  int64_t GetNavigationId() const { return id; }
  bool IsSameDocument() const { return same_doc; }
  bool HasCommitted() const { return committed; }
  bool IsInPrimaryMainFrame() const { return primary_main; }
  RenderFrameHost* GetRenderFrameHost() const { return frame; }
};

class Page {};

class WebContentsObserver;

struct UserDataHolder {
  virtual ~UserDataHolder() = default;
};

class WebContents {
 public:
  RenderFrameHost* main_frame = nullptr;
  RenderWidgetHostView view;
  bool destroyed = false;
  bool loading = false;
  Visibility visibility = Visibility::VISIBLE;
  std::vector<WebContentsObserver*> observers;
  std::map<std::type_index, std::unique_ptr<UserDataHolder>> user_data;

  ~WebContents() {
    destroyed = true;
    NotifyDestroyed();
    user_data.clear();
  }

  static WebContents* FromRenderFrameHost(RenderFrameHost* frame) {
    return frame ? frame->contents : nullptr;
  }
  RenderFrameHost* GetPrimaryMainFrame() { return main_frame; }
  RenderWidgetHostView* GetRenderWidgetHostView() { return &view; }
  bool IsBeingDestroyed() const { return destroyed; }
  bool IsLoading() const { return loading; }
  Visibility GetVisibility() const { return visibility; }
  base::ScopedClosureRunner IncrementCapturerCount(const gfx::Size&, bool, bool, bool) {
    return base::ScopedClosureRunner();
  }
  void AddObserver(WebContentsObserver* o) { observers.push_back(o); }
  void RemoveObserver(WebContentsObserver* o) {
    observers.erase(std::remove(observers.begin(), observers.end(), o),
                    observers.end());
  }
  void NotifyDestroyed();
  void NotifyDidFinishNavigation(NavigationHandle* nav);
  void NotifyRenderFrameDeleted(RenderFrameHost* frame);
  void NotifyVisibilityChanged(Visibility next);
};

class WebContentsObserver {
 public:
  explicit WebContentsObserver(WebContents* contents = nullptr) { Observe(contents); }
  virtual ~WebContentsObserver() { Observe(nullptr); }
  WebContents* web_contents() const { return contents_; }
  void Observe(WebContents* contents) {
    if (contents_) contents_->RemoveObserver(this);
    contents_ = contents;
    if (contents_) contents_->AddObserver(this);
  }
  virtual void DidStartNavigation(NavigationHandle*) {}
  virtual void DidFinishNavigation(NavigationHandle*) {}
  virtual void PrimaryPageChanged(Page&) {}
  virtual void RenderFrameCreated(RenderFrameHost*) {}
  virtual void RenderFrameDeleted(RenderFrameHost*) {}
  virtual void RenderFrameHostChanged(RenderFrameHost*, RenderFrameHost*) {}
  virtual void OnVisibilityChanged(Visibility) {}
  virtual void DidStartLoading() {}
  virtual void DidStopLoading() {}
  virtual void WebContentsDestroyed() {}
  virtual void PrimaryMainFrameRenderProcessGone(base::TerminationStatus) {}
 private:
  WebContents* contents_ = nullptr;
};

inline void WebContents::NotifyDestroyed() {
  auto copy = observers;
  for (WebContentsObserver* o : copy) {
    if (std::find(observers.begin(), observers.end(), o) != observers.end()) {
      o->WebContentsDestroyed();
    }
  }
}

inline void WebContents::NotifyDidFinishNavigation(NavigationHandle* nav) {
  auto copy = observers;
  for (WebContentsObserver* o : copy) {
    if (std::find(observers.begin(), observers.end(), o) != observers.end()) {
      o->DidFinishNavigation(nav);
    }
  }
}

inline void WebContents::NotifyRenderFrameDeleted(RenderFrameHost* frame) {
  auto copy = observers;
  for (WebContentsObserver* o : copy) {
    if (std::find(observers.begin(), observers.end(), o) != observers.end()) {
      o->RenderFrameDeleted(frame);
    }
  }
}

inline void WebContents::NotifyVisibilityChanged(Visibility next) {
  visibility = next;
  auto copy = observers;
  for (WebContentsObserver* o : copy) {
    if (std::find(observers.begin(), observers.end(), o) != observers.end()) {
      o->OnVisibilityChanged(next);
    }
  }
}

template <typename T>
class WebContentsUserData : public UserDataHolder {
 public:
  explicit WebContentsUserData(WebContents& contents) : contents_(&contents) {}
  WebContentsUserData() = default;
  WebContents& GetWebContents() { return *contents_; }
  static void CreateForWebContents(WebContents* contents) {
    if (!contents) return;
    auto key = std::type_index(typeid(T));
    if (contents->user_data.find(key) == contents->user_data.end()) {
      contents->user_data[key] = std::unique_ptr<T>(new T(contents));
    }
  }
  static T* FromWebContents(WebContents* contents) {
    if (!contents) return nullptr;
    auto it = contents->user_data.find(std::type_index(typeid(T)));
    return it == contents->user_data.end() ? nullptr : static_cast<T*>(it->second.get());
  }

 private:
  WebContents* contents_ = nullptr;
};

class HostZoomMap {
 public:
  static double GetZoomLevel(WebContents*) { return 0.0; }
};

class DevToolsAgentHostClient {
 public:
  virtual ~DevToolsAgentHostClient() = default;
  virtual void DispatchProtocolMessage(class DevToolsAgentHost*, base::span<const uint8_t>) = 0;
  virtual void AgentHostClosed(class DevToolsAgentHost*) = 0;
  virtual bool MayAttachToURL(const GURL&, bool) { return true; }
  virtual bool MayAttachToRenderFrameHost(RenderFrameHost*) { return true; }
  virtual bool IsTrusted() { return false; }
  virtual bool MayReadLocalFiles() { return false; }
  virtual bool MayWriteLocalFiles() { return false; }
};

class DevToolsAgentHost {
 public:
  static inline constexpr char kTypePage[] = "page";
  static inline constexpr char kTypeTab[] = "tab";
  WebContents* contents = nullptr;
  std::string type = kTypePage;
  std::string id = "target-1";
  std::function<void(DevToolsAgentHostClient*, std::string_view)> on_message;
  bool attached = false;
  int attach_count = 0;
  int detach_count = 0;
  static inline DevToolsAgentHost* g_instance = nullptr;
  static scoped_refptr<DevToolsAgentHost> GetOrCreateFor(WebContents*) {
    return scoped_refptr<DevToolsAgentHost>(g_instance);
  }
  std::string GetType() const { return type; }
  std::string GetId() const { return id; }
  WebContents* GetWebContents() { return contents; }
  bool AttachClient(DevToolsAgentHostClient*) {
    attached = true;
    ++attach_count;
    return true;
  }
  void DetachClient(DevToolsAgentHostClient*) {
    attached = false;
    ++detach_count;
  }
  void DispatchProtocolMessage(DevToolsAgentHostClient* client,
                               base::span<const uint8_t> msg) {
    if (on_message) {
      on_message(client, base::as_string_view(msg));
    }
  }
};

#define WEB_CONTENTS_USER_DATA_KEY_DECL() [[maybe_unused]] static int kUserDataKey
#define WEB_CONTENTS_USER_DATA_KEY_IMPL(Type) [[maybe_unused]] int Type::kUserDataKey = 0

inline DevToolsAgentHost* ArdiaDevToolsAgentHostForId(const std::string&) { return nullptr; }
inline int& SubresourceLoaderRefreshes() {
  static int refreshes = 0;
  return refreshes;
}
inline void ArdiaUpdateSubresourceLoaderFactories(WebContents*) {
  ++SubresourceLoaderRefreshes();
}

}
