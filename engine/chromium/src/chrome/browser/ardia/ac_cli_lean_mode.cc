// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_lean_mode.h"

#include <cstdint>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <utility>

#include "ardia/core/ac_content_hooks.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/memory/weak_ptr.h"
#include "base/strings/strcat.h"
#include "base/strings/string_util.h"
#include "base/task/sequenced_task_runner.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "content/public/browser/global_routing_id.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_user_data.h"
#include "mojo/public/cpp/bindings/pending_receiver.h"
#include "mojo/public/cpp/bindings/pending_remote.h"
#include "mojo/public/cpp/bindings/remote.h"
#include "net/base/net_errors.h"
#include "services/network/public/cpp/resource_request.h"
#include "services/network/public/cpp/self_deleting_url_loader_factory.h"
#include "services/network/public/cpp/url_loader_completion_status.h"
#include "services/network/public/cpp/url_loader_factory_builder.h"
#include "services/network/public/mojom/fetch_api.mojom.h"
#include "services/network/public/mojom/url_loader.mojom.h"
#include "services/network/public/mojom/url_loader_factory.mojom.h"
#include "url/gurl.h"

namespace ardia {
namespace {

class LeanModeState : public content::WebContentsUserData<LeanModeState> {
 public:
  ~LeanModeState() override = default;

  bool enabled() const { return !leases_.empty(); }

  base::ScopedClosureRunner Acquire() {
    const uint64_t id = next_id_++;
    const bool was_enabled = enabled();
    leases_.insert(id);
    if (!was_enabled) {
      policy_ = std::make_unique<CliPolicyWatch>(
          &GetWebContents(),
          base::BindRepeating(&LeanModeState::PolicyChanged,
                              weak_factory_.GetWeakPtr()));
      RefreshLoaders();
    }
    return base::ScopedClosureRunner(base::BindOnce(
        &LeanModeState::Release, weak_factory_.GetWeakPtr(), id));
  }

 private:
  explicit LeanModeState(content::WebContents* contents)
      : content::WebContentsUserData<LeanModeState>(*contents) {}
  friend class content::WebContentsUserData<LeanModeState>;

  void Release(uint64_t id) {
    if (leases_.erase(id) == 0 || !leases_.empty()) {
      return;
    }
    policy_.reset();
    RefreshLoaders();
  }

  void PolicyChanged() {
    if (leases_.empty() || !CliTabRefusal(&GetWebContents())) {
      return;
    }
    leases_.clear();
    RefreshLoaders();
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&LeanModeState::DropIdlePolicyWatch,
                                  weak_factory_.GetWeakPtr()));
  }

  void DropIdlePolicyWatch() {
    if (leases_.empty()) {
      policy_.reset();
    }
  }

  void RefreshLoaders() {
    if (!GetWebContents().IsBeingDestroyed()) {
      content::ArdiaUpdateSubresourceLoaderFactories(&GetWebContents());
    }
  }

  std::set<uint64_t> leases_;
  uint64_t next_id_ = 1;
  std::unique_ptr<CliPolicyWatch> policy_;
  base::WeakPtrFactory<LeanModeState> weak_factory_{this};
  WEB_CONTENTS_USER_DATA_KEY_DECL();
};

WEB_CONTENTS_USER_DATA_KEY_IMPL(LeanModeState);

bool IsLeanBlockedDestination(network::mojom::RequestDestination destination) {
  switch (destination) {
    case network::mojom::RequestDestination::kImage:
    case network::mojom::RequestDestination::kFont:
    case network::mojom::RequestDestination::kAudio:
    case network::mojom::RequestDestination::kVideo:
    case network::mojom::RequestDestination::kTrack:
      return true;
    default:
      return false;
  }
}

class LeanURLLoaderFactory : public network::SelfDeletingURLLoaderFactory {
 public:
  LeanURLLoaderFactory(
      mojo::PendingReceiver<network::mojom::URLLoaderFactory> loader_receiver,
      mojo::PendingRemote<network::mojom::URLLoaderFactory> target_factory,
      content::GlobalRenderFrameHostId frame,
      base::SelfDeletingPassKey pass_key)
      : network::SelfDeletingURLLoaderFactory(std::move(loader_receiver),
                                              pass_key),
        frame_(frame) {
    target_factory_.Bind(std::move(target_factory));
    target_factory_.set_disconnect_handler(
        base::BindOnce(&LeanURLLoaderFactory::OnTargetFactoryError,
                       base::Unretained(this)));
  }

  void CreateLoaderAndStart(
      mojo::PendingReceiver<network::mojom::URLLoader> loader_receiver,
      int32_t request_id,
      uint32_t options,
      const network::ResourceRequest& request,
      mojo::PendingRemote<network::mojom::URLLoaderClient> client,
      const net::MutableNetworkTrafficAnnotationTag& traffic_annotation)
      override {
    if (request.url.SchemeIsHTTPOrHTTPS() &&
        IsLeanBlockedDestination(request.destination) &&
        LeanModeBlocksRequestsFrom(content::RenderFrameHost::FromID(frame_))) {
      mojo::Remote<network::mojom::URLLoaderClient> client_remote(
          std::move(client));
      client_remote->OnComplete(
          network::URLLoaderCompletionStatus(net::ERR_BLOCKED_BY_CLIENT));
      return;
    }
    target_factory_->CreateLoaderAndStart(
        std::move(loader_receiver), request_id, options, request,
        std::move(client), traffic_annotation);
  }

 private:
  ~LeanURLLoaderFactory() override = default;

  void OnTargetFactoryError() { DisconnectReceiversAndDestroy(); }

  mojo::Remote<network::mojom::URLLoaderFactory> target_factory_;
  const content::GlobalRenderFrameHostId frame_;
};

}

LeanModeOutcome::LeanModeOutcome() = default;
LeanModeOutcome::LeanModeOutcome(bool enabled, base::ScopedClosureRunner lease)
    : enabled(enabled), lease(std::move(lease)) {}
LeanModeOutcome::LeanModeOutcome(LeanModeOutcome&&) = default;
LeanModeOutcome& LeanModeOutcome::operator=(LeanModeOutcome&&) = default;
LeanModeOutcome::~LeanModeOutcome() = default;

bool IsLeanModeEnabled(content::WebContents* contents) {
  if (!contents || contents->IsBeingDestroyed()) {
    return false;
  }
  LeanModeState* state = LeanModeState::FromWebContents(contents);
  return state && state->enabled();
}

bool LeanModeBlocksRequestsFrom(content::RenderFrameHost* frame) {
  if (!frame) {
    return false;
  }
  content::WebContents* contents =
      content::WebContents::FromRenderFrameHost(frame);
  return IsLeanModeEnabled(contents) && !CliTabRefusal(contents) &&
         !CliFrameRefused(frame);
}

void MaybeProxyLeanURLLoaderFactory(
    content::RenderFrameHost* frame,
    network::URLLoaderFactoryBuilder& factory_builder) {
  if (!frame ||
      !IsLeanModeEnabled(content::WebContents::FromRenderFrameHost(frame))) {
    return;
  }
  auto [receiver, remote] = factory_builder.Append();
  base::MakeSelfDeleting<LeanURLLoaderFactory>(
      std::move(receiver), std::move(remote), frame->GetGlobalId());
}

base::expected<LeanModeOutcome, std::string> RunSetLeanMode(
    const base::DictValue& params,
    content::WebContents* contents) {
  if (!contents || contents->IsBeingDestroyed()) {
    return base::unexpected("ardia: that target isn't a tab");
  }
  for (auto [key, value] : params) {
    if (key != "enabled") {
      std::string shown;
      base::TruncateUTF8ToByteSize(key, 64, &shown);
      return base::unexpected(base::StrCat({"ardia: unknown parameter ", shown}));
    }
  }
  const base::Value* raw_enabled = params.Find("enabled");
  if (!raw_enabled || !raw_enabled->is_bool()) {
    return base::unexpected("ardia: enabled must be a boolean");
  }
  if (!raw_enabled->GetBool()) {
    return LeanModeOutcome(false, base::ScopedClosureRunner());
  }
  if (CliTabRefusal(contents)) {
    return base::unexpected("ardia: DevTools can't inspect this tab");
  }
  LeanModeState::CreateForWebContents(contents);
  return LeanModeOutcome(true,
                         LeanModeState::FromWebContents(contents)->Acquire());
}

}
