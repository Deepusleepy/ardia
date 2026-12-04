#include <cstdio>
#include <cstdlib>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <utility>
#include <vector>

#define CHECK(cond)                                                          \
  do {                                                                       \
    if (!(cond)) {                                                           \
      std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__, __LINE__, \
                   #cond);                                                   \
      std::abort();                                                          \
    }                                                                        \
  } while (0)

#include "base/task/sequenced_task_runner.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_lean_mode.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "content/public/browser/web_contents.h"
#include "services/network/public/mojom/url_loader_factory.mojom.h"

namespace ardia {

static std::optional<std::string> g_tab_refusal;
static std::set<const content::RenderFrameHost*> g_refused_frames;
static std::map<CliPolicyWatch*, std::function<void()>> g_policy_watches;

std::optional<std::string> CliTabRefusal(content::WebContents*) {
  return g_tab_refusal;
}

bool CliFrameRefused(content::RenderFrameHost* frame) {
  return g_refused_frames.contains(frame);
}

CliPolicyWatch::CliPolicyWatch(content::WebContents*,
                               base::RepeatingClosure changed)
    : changed_(std::move(changed)) {
  g_policy_watches[this] = [this]() { Changed(); };
}

CliPolicyWatch::~CliPolicyWatch() {
  g_policy_watches.erase(this);
}

void CliPolicyWatch::Changed() {
  changed_.Run();
}

}

namespace {

using Destination = network::mojom::RequestDestination;

void PolicyChanged() {
  std::vector<std::function<void()>> watches;
  for (const auto& [watch, changed] : ardia::g_policy_watches) {
    watches.push_back(changed);
  }
  for (auto& changed : watches) {
    changed();
  }
}

class TargetFactory : public network::mojom::URLLoaderFactory {
 public:
  std::vector<std::string> forwarded;
  void CreateLoaderAndStart(
      mojo::PendingReceiver<network::mojom::URLLoader>,
      int32_t,
      uint32_t,
      const network::ResourceRequest& request,
      mojo::PendingRemote<network::mojom::URLLoaderClient>,
      const net::MutableNetworkTrafficAnnotationTag&) override {
    forwarded.push_back(request.url.spec());
  }
};

struct Tab {
  content::RenderFrameHost main;
  content::RenderFrameHost iframe;
  content::WebContents contents;
  TargetFactory target;

  Tab() {
    contents.main_frame = &main;
    main.contents = &contents;
    iframe.contents = &contents;
    iframe.parent = &main;
    main.children = {&iframe};
  }

  network::mojom::URLLoaderFactory* LoaderFor(content::RenderFrameHost* frame) {
    network::URLLoaderFactoryBuilder builder;
    builder.target = &target;
    ardia::MaybeProxyLeanURLLoaderFactory(frame, builder);
    return builder.appended.empty() ? &target : *builder.appended[0];
  }
};

bool Blocked(network::mojom::URLLoaderFactory* loader,
             const std::string& url,
             Destination destination) {
  network::mojom::URLLoaderClient client;
  network::ResourceRequest request;
  request.url = GURL(url);
  request.destination = destination;
  loader->CreateLoaderAndStart({}, 1, 0, request,
                               mojo::PendingRemote<network::mojom::URLLoaderClient>{&client},
                               {});
  CHECK(client.completions.empty() ||
        client.completions == std::vector<int>{net::ERR_BLOCKED_BY_CLIENT});
  return !client.completions.empty();
}

base::DictValue Enabled(bool enabled) {
  base::DictValue params;
  params.Set("enabled", enabled);
  return params;
}

void TestLeasesOverlapAndRelease() {
  Tab tab;
  const int refreshes = content::SubresourceLoaderRefreshes();
  CHECK(!ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(tab.LoaderFor(&tab.main) == &tab.target);

  auto first = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(first.has_value() && first->enabled);
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 1);
  CHECK(ardia::g_policy_watches.size() == 1);

  network::mojom::URLLoaderFactory* loader = tab.LoaderFor(&tab.main);
  CHECK(loader != &tab.target);
  CHECK(Blocked(loader, "https://cdn.example/a.png", Destination::kImage));
  CHECK(Blocked(loader, "http://cdn.example/f.woff2", Destination::kFont));
  CHECK(Blocked(loader, "https://cdn.example/v.mp4", Destination::kVideo));
  CHECK(Blocked(loader, "https://cdn.example/s.mp3", Destination::kAudio));
  CHECK(Blocked(loader, "https://cdn.example/t.vtt", Destination::kTrack));
  CHECK(!Blocked(loader, "https://cdn.example/app.js", Destination::kScript));
  CHECK(!Blocked(loader, "https://cdn.example/app.css", Destination::kStyle));
  CHECK(!Blocked(loader, "data:image/png;base64,AA==", Destination::kImage));
  CHECK(tab.target.forwarded.size() == 3);

  auto second = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(second.has_value() && second->enabled);
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 1);
  first->lease.RunAndReset();
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(Blocked(loader, "https://cdn.example/b.png", Destination::kImage));
  first->lease.RunAndReset();
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));

  auto off = ardia::RunSetLeanMode(Enabled(false), &tab.contents);
  CHECK(off.has_value() && !off->enabled);
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));

  second->lease.RunAndReset();
  CHECK(!ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 2);
  CHECK(ardia::g_policy_watches.empty());
  CHECK(!Blocked(loader, "https://cdn.example/c.png", Destination::kImage));
  CHECK(tab.LoaderFor(&tab.main) == &tab.target);
  network::SelfDeletingURLLoaderFactory::DestroyAll();
}

void TestAnAdminBlockedIframeIsNeverTouched() {
  Tab tab;
  auto lease = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(lease.has_value());
  network::mojom::URLLoaderFactory* main_loader = tab.LoaderFor(&tab.main);
  network::mojom::URLLoaderFactory* iframe_loader = tab.LoaderFor(&tab.iframe);

  ardia::g_refused_frames = {&tab.iframe};
  CHECK(!Blocked(iframe_loader, "https://ads.example/x.png", Destination::kImage));
  CHECK(Blocked(main_loader, "https://cdn.example/y.png", Destination::kImage));
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));

  ardia::g_refused_frames.clear();
  CHECK(Blocked(iframe_loader, "https://ads.example/x.png", Destination::kImage));

  ardia::g_tab_refusal = "DevTools is turned off for this tab by your administrator";
  CHECK(!Blocked(main_loader, "https://cdn.example/y.png", Destination::kImage));
  CHECK(!Blocked(iframe_loader, "https://ads.example/x.png", Destination::kImage));
  ardia::g_tab_refusal.reset();
  network::SelfDeletingURLLoaderFactory::DestroyAll();
}

void TestAPolicyChangeMidLeaseEndsEveryLease() {
  Tab tab;
  auto first = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  auto second = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(first.has_value() && second.has_value());
  network::mojom::URLLoaderFactory* loader = tab.LoaderFor(&tab.main);
  const int refreshes = content::SubresourceLoaderRefreshes();

  PolicyChanged();
  CHECK(ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes);

  ardia::g_tab_refusal = "DevTools is turned off for this tab by your administrator";
  PolicyChanged();
  CHECK(!ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 1);
  CHECK(ardia::g_policy_watches.size() == 1);
  base::SequencedTaskRunner::GetCurrentDefault()->Drain();
  CHECK(ardia::g_policy_watches.empty());

  auto refused = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(!refused.has_value());
  CHECK(refused.error() == "ardia: DevTools can't inspect this tab");

  ardia::g_tab_refusal.reset();
  CHECK(!Blocked(loader, "https://cdn.example/z.png", Destination::kImage));
  first->lease.RunAndReset();
  second->lease.RunAndReset();
  CHECK(!ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 1);

  auto again = ardia::RunSetLeanMode(Enabled(true), &tab.contents);
  CHECK(again.has_value() && ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(content::SubresourceLoaderRefreshes() == refreshes + 2);
  network::SelfDeletingURLLoaderFactory::DestroyAll();
}

void TestALeaseOutlivingItsTabIsHarmless() {
  base::ScopedClosureRunner lease;
  network::mojom::URLLoaderFactory* loader = nullptr;
  content::GlobalRenderFrameHostId gone_frame;
  {
    auto tab = std::make_unique<Tab>();
    auto outcome = ardia::RunSetLeanMode(Enabled(true), &tab->contents);
    CHECK(outcome.has_value());
    lease = std::move(outcome->lease);
    loader = tab->LoaderFor(&tab->main);
    gone_frame = tab->main.GetGlobalId();
  }
  CHECK(ardia::g_policy_watches.empty());
  CHECK(content::RenderFrameHost::FromID(gone_frame) == nullptr);
  CHECK(!ardia::LeanModeBlocksRequestsFrom(content::RenderFrameHost::FromID(gone_frame)));
  lease.RunAndReset();
  network::SelfDeletingURLLoaderFactory::DestroyAll();
  CHECK(loader != nullptr);
}

void TestParametersAreChecked() {
  Tab tab;
  base::DictValue unknown;
  unknown.Set("enabled", true).Set("everything", true);
  auto refused = ardia::RunSetLeanMode(unknown, &tab.contents);
  CHECK(!refused.has_value());
  CHECK(refused.error() == "ardia: unknown parameter everything");

  base::DictValue not_bool;
  not_bool.Set("enabled", 1);
  CHECK(ardia::RunSetLeanMode(not_bool, &tab.contents).error() ==
        "ardia: enabled must be a boolean");
  CHECK(ardia::RunSetLeanMode(base::DictValue(), &tab.contents).error() ==
        "ardia: enabled must be a boolean");
  CHECK(ardia::RunSetLeanMode(Enabled(true), nullptr).error() ==
        "ardia: that target isn't a tab");
  CHECK(!ardia::IsLeanModeEnabled(&tab.contents));
  CHECK(!ardia::LeanModeBlocksRequestsFrom(nullptr));
}

}

int main() {
  TestLeasesOverlapAndRelease();
  TestAnAdminBlockedIframeIsNeverTouched();
  TestAPolicyChangeMidLeaseEndsEveryLease();
  TestALeaseOutlivingItsTabIsHarmless();
  TestParametersAreChecked();
  std::printf("lean mode scenarios passed\n");
  return 0;
}
