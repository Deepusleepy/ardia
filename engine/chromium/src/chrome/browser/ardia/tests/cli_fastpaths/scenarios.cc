#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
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

#include "base/json/json_reader.h"
#include "base/json/json_writer.h"
#include "base/task/sequenced_task_runner.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_cdp.h"
#include "chrome/browser/ardia/ac_cli_hit_probe.h"
#include "chrome/browser/ardia/ac_cli_hit_probe_internal.h"
#include "chrome/browser/ardia/ac_cli_hit_tester.h"
#include "chrome/browser/ardia/ac_cli_ops.h"
#include "chrome/browser/ardia/ac_cli_owned_tabs.h"
#include "chrome/browser/ardia/ac_cli_page_model.h"
#include "chrome/browser/ardia/ac_cli_page_reader.h"
#include "chrome/browser/ardia/ac_cli_tab_probe_cache.h"
#include "chrome/browser/ardia/ac_cli_tab_ops.h"
#include "content/public/browser/devtools_agent_host.h"
#include "content/public/browser/devtools_agent_host_client.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/web_contents.h"

namespace ardia {

struct SentCdp {
  std::string method;
  base::DictValue params;
  CdpDone done;
  std::string session;
};

struct FakeCdpState {
  std::vector<SentCdp> sent;
  CdpEventSink event_sink;
  uint64_t dropped = 0;
  bool sync_reply = false;
  std::function<CdpResult(const std::string&, const base::DictValue&, const std::string&)> responder;
};

static FakeCdpState* g_cdp = nullptr;
static CdpSession* g_last_cdp = nullptr;
static int g_cdp_attach_count = 0;
static int g_cdp_detach_count = 0;
static content::DevToolsAgentHost g_default_host;
static content::RenderFrameHost* g_rfh_by_token_main = nullptr;
static content::RenderFrameHost* g_rfh_by_token_child = nullptr;
static std::vector<int> g_occlusion_candidates;
static int g_resolve_item = -1;
static bool g_any_frame_refused = false;
static std::map<CliPolicyWatch*, std::function<void()>> g_policy_watches;

EngineCliCounts& CliCounts() {
  static EngineCliCounts c;
  return c;
}
struct FakeCliOp {
  std::string owner;
  base::OnceClosure cancel;
};
static std::map<int, FakeCliOp> g_cli_ops;
static int g_next_cli_op = 1;

int RegisterCliOp(std::string_view owner, base::OnceClosure cancel) {
  const int id = g_next_cli_op++;
  g_cli_ops.emplace(id, FakeCliOp{std::string(owner), std::move(cancel)});
  return id;
}
void FinishCliOp(int id) { g_cli_ops.erase(id); }
std::optional<std::string> CliTabRefusal(content::WebContents*) { return std::nullopt; }
bool CliFrameRefused(content::RenderFrameHost*) { return false; }
bool CliAnyFrameRefused(content::WebContents*) { return g_any_frame_refused; }
bool ValidCliOwner(std::string_view) { return true; }
CliPolicyWatch::CliPolicyWatch(content::WebContents*, base::RepeatingClosure changed)
    : changed_(std::move(changed)) {
  g_policy_watches[this] = [this]() { this->Changed(); };
}
CliPolicyWatch::~CliPolicyWatch() {
  g_policy_watches.erase(this);
}
void CliPolicyWatch::Changed() {
  changed_.Run();
  ++pending_rechecks_;
}
void CliPolicyWatch::MatcherInstalled() {}
void CliPolicyWatch::Settled() {
  if (pending_rechecks_ > 0) --pending_rechecks_;
}

static void TriggerAllPolicyWatches() {
  std::vector<CliPolicyWatch*> keys;
  for (const auto& [k, v] : g_policy_watches) keys.push_back(k);
  for (CliPolicyWatch* k : keys) {
    auto it = g_policy_watches.find(k);
    if (it != g_policy_watches.end()) it->second();
  }
}


RefStore::RefStore(content::WebContents* contents)
    : content::WebContentsUserData<RefStore>(*contents),
      content::WebContentsObserver(contents) {}
RefStore::~RefStore() = default;
WEB_CONTENTS_USER_DATA_KEY_IMPL(RefStore);
std::string RefStore::RefFor(const PageModel&, int item) { return "e" + std::to_string(item); }
RefStore::Resolved RefStore::Resolve(const std::string&, const PageModel&) {
  RefStore::Resolved r;
  r.item = g_resolve_item;
  if (r.item < 0) r.error = "stale";
  return r;
}
void RefStore::DidFinishNavigation(content::NavigationHandle*) {}

base::DictValue RenderSnapshot(const PageModel&, RefStore*, const std::map<int, int>& occluded_by, const SnapshotRender& render) {
  base::DictValue out;
  out.Set("checks", static_cast<int>(render.checks));
  out.Set("occluded", static_cast<int>(occluded_by.size()));
  return out;
}
base::DictValue DescribeItem(const PageModel&, RefStore*, int) { return base::DictValue(); }
std::vector<int> OcclusionCandidates(const PageModel&, int, size_t limit) {
  std::vector<int> res = g_occlusion_candidates;
  if (res.size() > limit) res.resize(limit);
  return res;
}
content::RenderFrameHost* FrameWithToken(content::WebContents* contents, const std::string& token) {
  if (g_rfh_by_token_main && g_rfh_by_token_main->token == token) return g_rfh_by_token_main;
  if (g_rfh_by_token_child && g_rfh_by_token_child->token == token) return g_rfh_by_token_child;
  if (contents && contents->main_frame) {
    std::vector<content::RenderFrameHost*> stack{contents->main_frame};
    while (!stack.empty()) {
      content::RenderFrameHost* rfh = stack.back();
      stack.pop_back();
      if (rfh->token == token) return rfh;
      for (content::RenderFrameHost* child : rfh->children) stack.push_back(child);
    }
  }
  return nullptr;
}
bool HitFrameRefused(content::WebContents*, const PageModel&, int) { return false; }
bool ModelFramesRefused(content::WebContents*, const PageModel&) { return false; }
base::DictValue DescribeClick(const PageModel&, RefStore*, gfx::PointF, int, int) { return base::DictValue(); }
int ReportBlocker(const PageModel&, RefStore*, int, int, base::DictValue*) { return -1; }

CdpSession::CdpSession(CdpAccess access) : access_(access) {}
CdpSession::~CdpSession() {
  ++g_cdp_detach_count;
  if (g_last_cdp == this) g_last_cdp = nullptr;
}
std::unique_ptr<CdpSession> CdpSession::Attach(content::WebContents*, CdpAccess access, std::string*) {
  auto session = std::unique_ptr<CdpSession>(new CdpSession(access));
  session->host_ = scoped_refptr<content::DevToolsAgentHost>(&g_default_host);
  ++g_cdp_attach_count;
  g_last_cdp = session.get();
  return session;
}
void CdpSession::Send(std::string_view method, base::DictValue params, CdpDone done, std::string_view session_id, std::optional<base::TimeDelta>) {
  CHECK(g_cdp != nullptr);
  g_cdp->event_sink = event_sink_;
  if (g_cdp->dropped > 0) {
    dropped_events_ += g_cdp->dropped;
    g_cdp->dropped = 0;
  }
  if (g_cdp->sync_reply && g_cdp->responder) {
    auto res = g_cdp->responder(std::string(method), params, std::string(session_id));
    g_cdp->sent.push_back({std::string(method), std::move(params), CdpDone(), std::string(session_id)});
    if (done) std::move(done).Run(std::move(res));
    return;
  }
  g_cdp->sent.push_back({std::string(method), std::move(params), std::move(done), std::string(session_id)});
}
void CdpSession::DispatchProtocolMessage(content::DevToolsAgentHost*, base::span<const uint8_t>) {
  if (g_cdp && g_cdp->dropped > 0) {
    dropped_events_ += g_cdp->dropped;
    g_cdp->dropped = 0;
  }
}
void CdpSession::AgentHostClosed(content::DevToolsAgentHost*) {}
bool CdpSession::MayAttachToURL(const GURL&, bool) { return true; }
bool CdpSession::MayAttachToRenderFrameHost(content::RenderFrameHost*) { return true; }
bool CdpSession::IsTrusted() { return false; }
bool CdpSession::MayReadLocalFiles() { return false; }
bool CdpSession::MayWriteLocalFiles() { return false; }

namespace cli_hit_probe_internal {

HitProbeCounts& ProbeCounts() {
  static HitProbeCounts counts;
  return counts;
}

bool IsClickType(const std::string& type) {
  return type == "click" || type == "mousedown" || type == "mouseup" ||
         type == "pointerdown" || type == "pointerup";
}

std::string Clipped(const std::string& text, size_t bytes) {
  return text.size() <= bytes ? text : text.substr(0, bytes);
}

bool IsDocumentElement(const std::string& name) {
  return name == "HTML" || name == "BODY" || name == "#document";
}

bool FrameInspectable(content::RenderFrameHost* frame) { return frame != nullptr; }

bool ReachableFramesInspectable(content::WebContents*) { return true; }

content::RenderFrameHost* FrameWithId(content::WebContents* contents,
                                      const std::string& frame_id) {
  if (!contents || !contents->main_frame) return nullptr;
  return contents->main_frame->token == frame_id ? contents->main_frame : nullptr;
}

const std::string* ObjectId(const base::DictValue& result) {
  const base::DictValue* obj = result.FindDict("object");
  if (obj) return obj->FindString("objectId");
  const base::DictValue* res = result.FindDict("result");
  return res ? res->FindString("objectId") : nullptr;
}

std::pair<double, double> ScrollOf(const base::DictValue& metrics) {
  if (const base::DictValue* vp = metrics.FindDict("cssVisualViewport")) {
    return {vp->FindDouble("pageX").value_or(0.0),
            vp->FindDouble("pageY").value_or(0.0)};
  }
  return {0.0, 0.0};
}

std::optional<ProbeReply> ParseProbeReply(std::string_view message) {
  std::optional<base::DictValue> dict = base::JSONReader::ReadDict(message);
  if (!dict) return std::nullopt;
  std::optional<int> id = dict->FindInt("id");
  if (!id) return std::nullopt;
  ProbeReply reply;
  reply.id = *id;
  if (const base::DictValue* err = dict->FindDict("error")) {
    const std::string* msg = err->FindString("message");
    reply.error = msg ? *msg : std::string("error");
  } else if (base::DictValue* res = dict->FindDict("result")) {
    reply.result = std::move(*res);
  }
  return reply;
}

std::vector<std::string> AncestorObjects(const base::DictValue& properties,
                                         size_t limit) {
  std::vector<std::string> out;
  const base::ListValue* list = properties.FindList("result");
  if (!list) return out;
  for (const base::Value& entry : *list) {
    if (out.size() >= limit) break;
    const base::DictValue* d = entry.GetIfDict();
    const base::DictValue* v = d ? d->FindDict("value") : nullptr;
    const std::string* id = v ? v->FindString("objectId") : nullptr;
    if (id && !id->empty()) out.push_back(*id);
  }
  return out;
}

}

}

void ac_cli_wait_settled(ardia::ArgsCall& call);

namespace {

base::DictValue MakeAxProp(const char* name, base::Value val) {
  return base::DictValue()
      .Set("name", name)
      .Set("value", base::DictValue().Set("value", std::move(val)));
}

base::DictValue MakeAxNode(int id, int parent, int dom, const char* role, const char* name, base::ListValue props, base::ListValue children) {
  base::DictValue n;
  n.Set("nodeId", std::to_string(id));
  if (parent >= 0) n.Set("parentId", std::to_string(parent));
  if (dom > 0) n.Set("backendDOMNodeId", dom);
  n.Set("role", base::DictValue().Set("value", role));
  n.Set("name", base::DictValue().Set("value", name));
  n.Set("properties", std::move(props));
  n.Set("childIds", std::move(children));
  return n;
}

void TestPageModelAndBlocker() {
  std::vector<ardia::FrameRead> frames(1);
  frames[0].token = "F1";
  base::ListValue root_children;
  for (int i = 1; i <= 2000; ++i) root_children.Append(std::to_string(i + 1));

  base::ListValue root_props;
  root_props.Append(MakeAxProp("url", base::Value("https://example.com/")));
  frames[0].ax_nodes.Append(MakeAxNode(1, -1, 1, "RootWebArea", "App", std::move(root_props), std::move(root_children)));

  ardia::DocRead doc;
  doc.classified = true;
  doc.url = "https://example.com/";
  doc.known.insert(1);
  doc.rects[1] = gfx::RectF(0, 0, 1280, 800);

  for (int i = 1; i <= 2000; ++i) {
    base::ListValue p;
    if (i == 1) {
      p.Append(MakeAxProp("pressed", base::Value("true")));
      p.Append(MakeAxProp("checked", base::Value("mixed")));
      p.Append(MakeAxProp("expanded", base::Value(false)));
      p.Append(MakeAxProp("focused", base::Value(true)));
      p.Append(MakeAxProp("disabled", base::Value("true")));
    } else if (i == 2) {
      p.Append(MakeAxProp("pressed", base::Value("true")));
      p.Append(MakeAxProp("editable", base::Value("plaintext")));
    } else if (i == 3) {
      p.Append(MakeAxProp("modal", base::Value(true)));
    }
    const char* role = i == 3 ? "dialog" : "button";
    frames[0].ax_nodes.Append(MakeAxNode(i + 1, 1, i + 10, role, "Btn", std::move(p), base::ListValue()));
    doc.known.insert(i + 10);
    doc.rects[i + 10] = gfx::RectF(10, 10, 80, 30);
  }
  std::map<std::string, ardia::DocRead> docs;
  docs["F1"] = std::move(doc);

  std::string err;
  auto t0 = std::chrono::steady_clock::now();
  std::optional<ardia::PageModel> model;
  for (int r = 0; r < 50; ++r) {
    model = ardia::BuildPageModel(frames, docs, 1.0, gfx::SizeF(1280, 800), &err);
    CHECK(model.has_value());
  }
  auto t1 = std::chrono::steady_clock::now();
  double build_ms = std::chrono::duration<double, std::milli>(t1 - t0).count() / 50.0;
  std::printf("BENCH build_page_model_2000_nodes_ms=%.3f\n", build_ms);

  CHECK(model->items.size() == 2001);
  CHECK(model->items[1].checked == 2);
  CHECK(model->items[1].expanded == 0);
  CHECK(model->items[1].focused == true);
  CHECK(model->items[1].disabled == true);
  CHECK(model->items[2].checked == 1);
  CHECK(model->items[3].modal == true);
  CHECK(model->modal == 3);
  CHECK(ardia::BlockerOf(*model, 3, 1) == 3);
  CHECK(ardia::BlockerOf(*model, 1, 0) == -1);

  ardia::PageModel deep;
  deep.items.resize(10001);
  deep.items[0].parent = -1;
  for (int i = 1; i <= 5000; ++i) {
    deep.items[i].parent = i - 1;
  }
  deep.items[5001].parent = 0;
  for (int i = 5002; i <= 10000; ++i) {
    deep.items[i].parent = i - 1;
  }
  auto d0 = std::chrono::steady_clock::now();
  for (int r = 0; r < 40; ++r) {
    CHECK(ardia::BlockerOf(deep, 10000, 5000) == 5001);
  }
  auto d1 = std::chrono::steady_clock::now();
  double deep_ms = std::chrono::duration<double, std::milli>(d1 - d0).count();
  std::printf("BENCH blocker_of_deep_10k_x40_ms=%.2f\n", deep_ms);
}

void TestPageReaderParallelAndHitTester() {
  ardia::FakeCdpState cdp_state;
  ardia::g_cdp = &cdp_state;

  content::RenderFrameHost main_rfh;
  main_rfh.token = "F1";
  content::RenderFrameHost child_rfh;
  child_rfh.token = "F2";
  child_rfh.parent = &main_rfh;
  child_rfh.cross_process = true;
  main_rfh.children.push_back(&child_rfh);
  ardia::g_rfh_by_token_main = &main_rfh;
  ardia::g_rfh_by_token_child = &child_rfh;

  content::WebContents wc;
  wc.main_frame = &main_rfh;

  std::map<std::string, std::string> children = {{"F2", "S2"}};
  std::string attach_err;
  auto probe = ardia::CdpSession::Attach(&wc, ardia::CdpAccess{}, &attach_err);

  ardia::PageReader reader(&wc, probe.get(), &children, 1.0);
  std::optional<ardia::PageModel> built;
  reader.Read([&](base::expected<ardia::PageModel, std::string> res) {
    CHECK(res.has_value());
    built = std::move(res.value());
  });

  bool has_metrics = false;
  bool has_snap_main = false;
  bool has_snap_child = false;
  bool has_ax_main = false;
  bool has_ax_child = false;
  bool has_owner = false;
  for (const auto& s : cdp_state.sent) {
    if (s.method == "Page.getLayoutMetrics") has_metrics = true;
    if (s.method == "DOMSnapshot.captureSnapshot" && s.session.empty()) has_snap_main = true;
    if (s.method == "DOMSnapshot.captureSnapshot" && s.session == "S2") has_snap_child = true;
    if (s.method == "Accessibility.getFullAXTree" && *s.params.FindString("frameId") == "F1") has_ax_main = true;
    if (s.method == "Accessibility.getFullAXTree" && *s.params.FindString("frameId") == "F2") has_ax_child = true;
    if (s.method == "DOM.getFrameOwner") has_owner = true;
  }
  CHECK(has_metrics && has_snap_main && has_snap_child && has_ax_main && has_ax_child && has_owner);
  CHECK(cdp_state.sent.size() == 6);

  auto sent = std::move(cdp_state.sent);
  cdp_state.sent.clear();
  for (auto& s : sent) {
    if (s.method == "Page.getLayoutMetrics") {
      std::move(s.done).Run(base::DictValue().Set(
          "cssVisualViewport",
          base::DictValue().Set("clientWidth", 1000.0).Set("clientHeight", 700.0).Set("pageX", 15.0).Set("pageY", 40.0)));
    } else if (s.method == "DOMSnapshot.captureSnapshot") {
      const char* fid = s.session.empty() ? "F1" : "F2";
      base::ListValue strings;
      strings.Append(fid).Append("https://example.com/").Append("#document").Append("BUTTON");
      base::DictValue nodes;
      nodes.Set("backendNodeId", base::ListValue().Append(1).Append(10));
      nodes.Set("nodeName", base::ListValue().Append(2).Append(3));
      nodes.Set("attributes", base::ListValue().Append(base::ListValue()).Append(base::ListValue()));
      base::DictValue layout;
      layout.Set("nodeIndex", base::ListValue().Append(0).Append(1));
      layout.Set("bounds", base::ListValue()
                               .Append(base::ListValue().Append(0).Append(0).Append(1000).Append(700))
                               .Append(base::ListValue().Append(20).Append(50).Append(100).Append(40)));
      base::DictValue doc;
      doc.Set("frameId", 0).Set("documentURL", 1).Set("scrollOffsetX", 0.0).Set("scrollOffsetY", 0.0).Set("nodes", std::move(nodes)).Set("layout", std::move(layout));
      std::move(s.done).Run(base::DictValue().Set("strings", std::move(strings)).Set("documents", base::ListValue().Append(std::move(doc))));
    } else if (s.method == "Accessibility.getFullAXTree") {
      base::ListValue rprops;
      rprops.Append(MakeAxProp("url", base::Value("https://example.com/")));
      base::ListValue nodes;
      nodes.Append(MakeAxNode(1, -1, 1, "RootWebArea", "Root", std::move(rprops), base::ListValue().Append("2")));
      nodes.Append(MakeAxNode(2, 1, 10, "button", "Go", base::ListValue(), base::ListValue()));
      std::move(s.done).Run(base::DictValue().Set("nodes", std::move(nodes)));
    } else if (s.method == "DOM.getFrameOwner") {
      std::move(s.done).Run(base::DictValue().Set("backendNodeId", 99));
    }
  }
  CHECK(built.has_value());
  CHECK(built->main_scroll.x() == 15.0f && built->main_scroll.y() == 40.0f);

  ardia::FrameHitTester tester;
  tester.Use(probe.get(), &*built);
  tester.SeedScroll(std::string(), built->main_scroll);
  cdp_state.sent.clear();
  int hit_result = -99;
  tester.HitAt(gfx::PointF(50, 60), [&](int item) { hit_result = item; });
  CHECK(cdp_state.sent.size() == 1);
  CHECK(cdp_state.sent[0].method == "DOM.getNodeForLocation");
  CHECK(cdp_state.sent[0].params.FindInt("x").value() == 65);
  CHECK(cdp_state.sent[0].params.FindInt("y").value() == 100);
  std::move(cdp_state.sent[0].done).Run(base::DictValue().Set("backendNodeId", 10).Set("frameId", "F1"));
  CHECK(hit_result == 1);

  tester.ForgetScroll();
  cdp_state.sent.clear();
  int hit_a = -99;
  int hit_b = -99;
  tester.HitAt(gfx::PointF(10, 10), [&](int item) { hit_a = item; });
  tester.HitAt(gfx::PointF(20, 20), [&](int item) { hit_b = item; });
  CHECK(cdp_state.sent.size() == 1);
  CHECK(cdp_state.sent[0].method == "Page.getLayoutMetrics");
  auto mcall = std::move(cdp_state.sent[0]);
  cdp_state.sent.clear();
  std::move(mcall.done).Run(base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 0.0).Set("pageY", 0.0)));
  CHECK(cdp_state.sent.size() == 2);
  CHECK(cdp_state.sent[0].method == "DOM.getNodeForLocation");
  CHECK(cdp_state.sent[1].method == "DOM.getNodeForLocation");
  std::move(cdp_state.sent[0].done).Run(base::DictValue().Set("backendNodeId", 10).Set("frameId", "F1"));
  std::move(cdp_state.sent[1].done).Run(base::DictValue().Set("backendNodeId", 10).Set("frameId", "F1"));
  CHECK(hit_a == 1 && hit_b == 1);

  {
    auto dying = std::make_unique<ardia::FrameHitTester>();
    dying->Use(probe.get(), &*built);
    cdp_state.sent.clear();
    int w1 = -99;
    int w2 = -99;
    dying->HitAt(gfx::PointF(1e9f, 0.0f), [&](int item) {
      w1 = item;
      dying.reset();
    });
    dying->HitAt(gfx::PointF(20.0f, 20.0f), [&](int item) { w2 = item; });
    CHECK(cdp_state.sent.size() == 1);
    auto m_destroy = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(m_destroy.done).Run(base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 0.0).Set("pageY", 0.0)));
    CHECK(w1 == -1 && w2 == -1);
    CHECK(cdp_state.sent.empty());
  }

  {
    ardia::FrameHitTester resetter;
    resetter.Use(probe.get(), &*built);
    cdp_state.sent.clear();
    int w1 = -99;
    int w2 = -99;
    resetter.HitAt(gfx::PointF(1e9f, 0.0f), [&](int item) {
      w1 = item;
      resetter.ForgetScroll();
    });
    resetter.HitAt(gfx::PointF(20.0f, 20.0f), [&](int item) { w2 = item; });
    CHECK(cdp_state.sent.size() == 1);
    auto m_reset = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(m_reset.done).Run(base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 0.0).Set("pageY", 0.0)));
    CHECK(w1 == -1 && w2 == -1);
    CHECK(cdp_state.sent.empty());

    int dropped_hit = -99;
    resetter.HitAt(gfx::PointF(20.0f, 20.0f), [&](int item) { dropped_hit = item; });
    CHECK(cdp_state.sent.size() == 1);
    auto stale_metrics = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    resetter.ForgetScroll();
    CHECK(dropped_hit == -1);
    std::move(stale_metrics.done).Run(base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 5.0).Set("pageY", 5.0)));
    CHECK(cdp_state.sent.empty());

    resetter.SeedScroll(std::string(), gfx::Vector2dF());
    int stale_located = -99;
    resetter.HitAt(gfx::PointF(20.0f, 20.0f), [&](int item) { stale_located = item; });
    CHECK(cdp_state.sent.size() == 1);
    auto loc_call = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    resetter.ForgetScroll();
    std::move(loc_call.done).Run(base::DictValue().Set("backendNodeId", 10).Set("frameId", "F1"));
    CHECK(stale_located == -1);
  }

  ardia::g_cdp = nullptr;
}

void TestParallelOcclusionBurst() {
  ardia::FakeCdpState cdp_state;
  ardia::g_cdp = &cdp_state;

  content::RenderFrameHost main_rfh;
  main_rfh.token = "F1";
  ardia::g_rfh_by_token_main = &main_rfh;
  ardia::g_rfh_by_token_child = nullptr;
  content::WebContents wc;
  wc.main_frame = &main_rfh;

  ardia::g_occlusion_candidates = {1, 2, 3, 4, 5, 6, 7, 8};

  ardia::TabOpArgs args;
  args.kind = ardia::TabOpKind::kSnapshot;
  args.occlusion = true;

  bool done = false;
  int checks = 0;
  ardia::Reply reply;
  reply.on_ok = [&](base::DictValue out) {
    done = true;
    checks = out.FindInt("checks").value_or(0);
  };
  reply.on_err = [&](std::string e) {
    std::fprintf(stderr, "TabOp failed: %s\n", e.c_str());
    CHECK(false);
  };
  ardia::StartTabOp(&wc, args, std::move(reply));

  CHECK(cdp_state.sent.size() == 1);
  CHECK(cdp_state.sent[0].method == "Target.setAutoAttach");
  auto attach = std::move(cdp_state.sent[0]);
  cdp_state.sent.clear();
  std::move(attach.done).Run(base::DictValue());

  CHECK(cdp_state.sent.size() == 3);
  auto burst = std::move(cdp_state.sent);
  cdp_state.sent.clear();
  for (auto& s : burst) {
    if (s.method == "Page.getLayoutMetrics") {
      std::move(s.done).Run(base::DictValue().Set(
          "cssVisualViewport",
          base::DictValue().Set("clientWidth", 1000.0).Set("clientHeight", 700.0).Set("pageX", 0.0).Set("pageY", 0.0)));
    } else if (s.method == "DOMSnapshot.captureSnapshot") {
      base::ListValue strings;
      strings.Append("F1").Append("https://example.com/").Append("#document").Append("BUTTON");
      base::ListValue b_ids;
      base::ListValue n_names;
      base::ListValue attrs;
      base::ListValue l_nodes;
      base::ListValue bounds;
      b_ids.Append(1);
      n_names.Append(2);
      attrs.Append(base::ListValue());
      l_nodes.Append(0);
      bounds.Append(base::ListValue().Append(0).Append(0).Append(1000).Append(700));
      for (int i = 1; i <= 8; ++i) {
        b_ids.Append(10 + i);
        n_names.Append(3);
        attrs.Append(base::ListValue());
        l_nodes.Append(i);
        bounds.Append(base::ListValue().Append(i * 40).Append(20).Append(30).Append(30));
      }
      base::DictValue nodes;
      nodes.Set("backendNodeId", std::move(b_ids)).Set("nodeName", std::move(n_names)).Set("attributes", std::move(attrs));
      base::DictValue layout;
      layout.Set("nodeIndex", std::move(l_nodes)).Set("bounds", std::move(bounds));
      base::DictValue doc;
      doc.Set("frameId", 0).Set("documentURL", 1).Set("scrollOffsetX", 0.0).Set("scrollOffsetY", 0.0).Set("nodes", std::move(nodes)).Set("layout", std::move(layout));
      std::move(s.done).Run(base::DictValue().Set("strings", std::move(strings)).Set("documents", base::ListValue().Append(std::move(doc))));
    } else if (s.method == "Accessibility.getFullAXTree") {
      base::ListValue rprops;
      rprops.Append(MakeAxProp("url", base::Value("https://example.com/")));
      base::ListValue ch;
      for (int i = 1; i <= 8; ++i) ch.Append(std::to_string(i + 1));
      base::ListValue nodes;
      nodes.Append(MakeAxNode(1, -1, 1, "RootWebArea", "Root", std::move(rprops), std::move(ch)));
      for (int i = 1; i <= 8; ++i) {
        nodes.Append(MakeAxNode(i + 1, 1, 10 + i, "button", "B", base::ListValue(), base::ListValue()));
      }
      std::move(s.done).Run(base::DictValue().Set("nodes", std::move(nodes)));
    }
  }

  CHECK(cdp_state.sent.size() == 8);
  for (size_t i = 0; i < 8; ++i) {
    CHECK(cdp_state.sent[i].method == "DOM.getNodeForLocation");
  }
  auto hits = std::move(cdp_state.sent);
  cdp_state.sent.clear();
  for (size_t i = 0; i < 8; ++i) {
    std::move(hits[i].done).Run(base::DictValue().Set("backendNodeId", static_cast<int>(11 + i)).Set("frameId", "F1"));
  }
  CHECK(done);
  CHECK(checks == 8);
  base::SequencedTaskRunner::GetCurrentDefault()->Drain();
  ardia::g_cdp = nullptr;
}

void TestSettleEventDriven() {
  base::OneShotTimer::ClearAll();
  base::TimeTicks::MockNow() = base::TimeTicks();
  ardia::FakeCdpState cdp_state;
  ardia::g_cdp = &cdp_state;

  content::RenderFrameHost main_rfh;
  main_rfh.token = "F1";
  content::WebContents wc;
  wc.main_frame = &main_rfh;
  ardia::StubTab() = &wc;

  bool settled_ok = false;
  double waited_ms = -1.0;
  ardia::ArgsCall call;
  call.args_.Set("tab", 1).Set("quietMs", 250).Set("idle", false).Set("frame", false);
  call.reply_.on_ok = [&](base::DictValue out) {
    settled_ok = out.FindBool("settled").value_or(false);
    waited_ms = out.FindDouble("waitedMs").value_or(-1.0);
  };
  call.reply_.on_err = [&](std::string e) {
    std::fprintf(stderr, "SettleOp failed: %s\n", e.c_str());
    CHECK(false);
  };
  ac_cli_wait_settled(call);

  CHECK(cdp_state.sent.size() == 2);
  CHECK(cdp_state.sent[1].method == "Network.enable");
  auto net_on = std::move(cdp_state.sent[1]);
  cdp_state.sent.clear();
  std::move(net_on.done).Run(base::DictValue());

  CHECK(cdp_state.event_sink);
  cdp_state.event_sink.Run("Network.requestWillBeSent", base::DictValue().Set("requestId", "r1"), "", 10);
  base::OneShotTimer::AdvanceAndRun(base::Milliseconds(100));
  CHECK(!settled_ok);

  cdp_state.event_sink.Run("Network.loadingFinished", base::DictValue().Set("requestId", "r1"), "", 10);
  base::OneShotTimer::AdvanceAndRun(base::Milliseconds(249));
  CHECK(!settled_ok);
  base::OneShotTimer::AdvanceAndRun(base::Milliseconds(1));
  CHECK(settled_ok);
  CHECK(waited_ms == 350.0);

  base::SequencedTaskRunner::GetCurrentDefault()->Drain();
  base::OneShotTimer::ClearAll();

  bool retry_settled = false;
  int idle_attempts = 0;
  ardia::ArgsCall call2;
  call2.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", true).Set("frame", false);
  call2.reply_.on_ok = [&](base::DictValue out) {
    retry_settled = out.FindBool("settled").value_or(false);
  };
  ac_cli_wait_settled(call2);
  CHECK(cdp_state.sent.size() == 3);
  CHECK(cdp_state.sent[1].method == "Network.enable");
  CHECK(cdp_state.sent[2].method == "Page.createIsolatedWorld");
  auto net_on2 = std::move(cdp_state.sent[1]);
  auto w1 = std::move(cdp_state.sent[2]);
  cdp_state.sent.clear();
  std::move(net_on2.done).Run(base::DictValue());
  CHECK(cdp_state.sent.empty());
  ++idle_attempts;
  std::move(w1.done).Run(base::unexpected<std::string>("not ready"));
  CHECK(cdp_state.sent.size() == 1 && cdp_state.sent[0].method == "Page.createIsolatedWorld");
  auto w_fresh = std::move(cdp_state.sent[0]);
  cdp_state.sent.clear();
  std::move(w_fresh.done).Run(base::unexpected<std::string>("not ready"));
  CHECK(cdp_state.sent.empty());
  base::OneShotTimer::AdvanceAndRun(base::Milliseconds(16));
  CHECK(cdp_state.sent.size() == 1 && cdp_state.sent[0].method == "Page.createIsolatedWorld");
  ++idle_attempts;
  auto w2 = std::move(cdp_state.sent[0]);
  cdp_state.sent.clear();
  std::move(w2.done).Run(base::DictValue().Set("executionContextId", 7));
  CHECK(cdp_state.sent.size() == 1 && cdp_state.sent[0].method == "Runtime.evaluate");
  auto ev = std::move(cdp_state.sent[0]);
  cdp_state.sent.clear();
  std::move(ev.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
  CHECK(retry_settled);
  CHECK(idle_attempts == 2);

  base::SequencedTaskRunner::GetCurrentDefault()->Drain();
  base::OneShotTimer::ClearAll();

  {
    base::TimeTicks::MockNow() = base::TimeTicks();
    bool drop_req_settled = false;
    ardia::ArgsCall call3;
    call3.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", false).Set("frame", false);
    call3.reply_.on_ok = [&](base::DictValue out) {
      drop_req_settled = out.FindBool("settled").value_or(false);
    };
    ac_cli_wait_settled(call3);
    auto net_on3 = std::move(cdp_state.sent[1]);
    cdp_state.sent.clear();
    wc.loading = true;
    std::move(net_on3.done).Run(base::DictValue());
    wc.loading = false;
    cdp_state.dropped = 1;
    ardia::g_last_cdp->DispatchProtocolMessage(nullptr, {});
    cdp_state.event_sink.Run("Network.requestWillBeSent", base::DictValue().Set("requestId", "r_drop"), "", 10);
    CHECK(!drop_req_settled);
    cdp_state.event_sink.Run("Network.loadingFinished", base::DictValue().Set("requestId", "r_drop"), "", 10);
    CHECK(drop_req_settled);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    base::TimeTicks::MockNow() = base::TimeTicks();
    bool iframe_settled = false;
    int iframe_loops = 0;
    ardia::ArgsCall call4;
    call4.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", true).Set("frame", false);
    call4.reply_.on_ok = [&](base::DictValue out) {
      iframe_settled = out.FindBool("settled").value_or(false);
      iframe_loops = out.FindInt("loops").value_or(0);
    };
    ac_cli_wait_settled(call4);
    CHECK(cdp_state.sent.size() == 3);
    auto net_on4 = std::move(cdp_state.sent[1]);
    auto warm4 = std::move(cdp_state.sent[2]);
    cdp_state.sent.clear();
    std::move(warm4.done).Run(base::DictValue().Set("executionContextId", 9));
    std::move(net_on4.done).Run(base::DictValue());
    CHECK(cdp_state.sent.size() == 1 && cdp_state.sent[0].method == "Runtime.evaluate");
    cdp_state.sent.clear();
    cdp_state.dropped = 1;
    ardia::g_last_cdp->DispatchProtocolMessage(nullptr, {});
    base::DictValue attach_params;
    attach_params.Set("sessionId", "S_CHILD")
        .Set("targetInfo", base::DictValue().Set("type", "iframe"));
    cdp_state.event_sink.Run("Target.attachedToTarget", std::move(attach_params), "", 10);
    CHECK(!iframe_settled);
    CHECK(cdp_state.sent.size() == 2);
    CHECK(cdp_state.sent[0].method == "Target.setAutoAttach" && cdp_state.sent[0].session == "S_CHILD");
    CHECK(cdp_state.sent[1].method == "Network.enable" && cdp_state.sent[1].session == "S_CHILD");
    cdp_state.sent.clear();
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(15));
    CHECK(cdp_state.sent.empty());
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(1));
    CHECK(cdp_state.sent.size() == 1 && cdp_state.sent[0].method == "Runtime.evaluate");
    auto ev2 = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev2.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(iframe_settled && iframe_loops == 1);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    base::TimeTicks::MockNow() = base::TimeTicks();
    bool fallback_settled = false;
    double fallback_waited = -1.0;
    wc.loading = true;
    ardia::ArgsCall call5;
    call5.args_.Set("tab", 1).Set("quietMs", 100).Set("idle", false).Set("frame", false);
    call5.reply_.on_ok = [&](base::DictValue out) {
      fallback_settled = out.FindBool("settled").value_or(false);
      fallback_waited = out.FindDouble("waitedMs").value_or(-1.0);
    };
    ac_cli_wait_settled(call5);
    auto net_on5 = std::move(cdp_state.sent[1]);
    cdp_state.sent.clear();
    std::move(net_on5.done).Run(base::DictValue());
    wc.loading = false;
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(249));
    CHECK(!fallback_settled);
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(1));
    CHECK(fallback_settled && fallback_waited == 250.0);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    base::TimeTicks::MockNow() = base::TimeTicks();
    bool burst_settled = false;
    int burst_seen = 0;
    ardia::ArgsCall call6;
    call6.args_.Set("tab", 1).Set("quietMs", 50).Set("idle", false).Set("frame", false);
    call6.reply_.on_ok = [&](base::DictValue out) {
      burst_settled = out.FindBool("settled").value_or(false);
      if (const base::DictValue* net = out.FindDict("network")) {
        burst_seen = net->FindInt("seen").value_or(0);
      }
    };
    ac_cli_wait_settled(call6);
    auto net_on6 = std::move(cdp_state.sent[1]);
    cdp_state.sent.clear();
    std::move(net_on6.done).Run(base::DictValue());
    for (int i = 0; i < 200; ++i) {
      cdp_state.event_sink.Run("Network.requestWillBeSent", base::DictValue().Set("requestId", "b" + std::to_string(i)), "", 10);
    }
    for (int i = 0; i < 200; ++i) {
      cdp_state.event_sink.Run("Network.loadingFinished", base::DictValue().Set("requestId", "b" + std::to_string(i)), "", 10);
    }
    CHECK(!burst_settled);
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(50));
    CHECK(burst_settled && burst_seen == 200);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  ardia::StubTab() = nullptr;
  ardia::g_cdp = nullptr;
}

void TestHitProbeParallelAncestors() {
  content::RenderFrameHost main_rfh;
  main_rfh.token = "MAIN";
  content::WebContents wc;
  wc.main_frame = &main_rfh;
  content::DevToolsAgentHost host;
  host.contents = &wc;
  content::DevToolsAgentHost::g_instance = &host;

  struct QueuedMsg {
    content::DevToolsAgentHostClient* client;
    int id;
    std::string method;
    base::DictValue params;
  };
  std::vector<QueuedMsg> queue;
  host.on_message = [&](content::DevToolsAgentHostClient* client, std::string_view raw) {
    auto parsed = base::JSONReader::ReadDict(raw);
    CHECK(parsed.has_value());
    int id = parsed->FindInt("id").value_or(0);
    const std::string* method = parsed->FindString("method");
    const base::DictValue* params = parsed->FindDict("params");
    queue.push_back({client, id, method ? *method : "",
                     params ? params->Clone() : base::DictValue()});
  };

  auto send_reply = [&](content::DevToolsAgentHostClient* client, int id,
                        base::DictValue result) {
    auto json = base::WriteJson(base::DictValue().Set("id", id).Set("result", std::move(result)));
    CHECK(json.has_value());
    client->DispatchProtocolMessage(&host, base::as_byte_span(*json));
  };
  auto send_err = [&](content::DevToolsAgentHostClient* client, int id,
                      std::string msg) {
    auto json = base::WriteJson(
        base::DictValue().Set("id", id).Set("error", base::DictValue().Set("message", msg)));
    CHECK(json.has_value());
    client->DispatchProtocolMessage(&host, base::as_byte_span(*json));
  };

  std::map<std::string, int> ancestor_commands;
  auto run_probe = [&](int listener_idx, int error_idx, bool doc_listener, int ancestor_count) {
    queue.clear();
    ancestor_commands.clear();
    base::expected<base::DictValue, std::string> outcome = base::unexpected(std::string("unset"));
    auto cancel = ardia::StartHitProbe(
        &wc, 10.0, 20.0, std::nullopt,
        base::BindOnce([&](base::expected<base::DictValue, std::string> res) {
          outcome = std::move(res);
        }));
    int batches = 0;
    int max_batch = 0;
    while (!queue.empty()) {
      auto batch = std::move(queue);
      queue.clear();
      ++batches;
      if (static_cast<int>(batch.size()) > max_batch) {
        max_batch = static_cast<int>(batch.size());
      }
      for (auto& msg : batch) {
        const bool for_ancestor =
            msg.params.FindString("objectId") ||
            (msg.method == "DOM.resolveNode" && msg.params.FindInt("backendNodeId").value_or(100) != 100);
        if (for_ancestor) {
          ++ancestor_commands[msg.method];
        }
        if (msg.method == "Page.getLayoutMetrics") {
          send_reply(msg.client, msg.id, base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 0.0).Set("pageY", 0.0)));
        } else if (msg.method == "DOM.getNodeForLocation") {
          send_reply(msg.client, msg.id, base::DictValue().Set("backendNodeId", 100).Set("frameId", "MAIN"));
        } else if (msg.method == "DOM.describeNode") {
          const std::string* oid = msg.params.FindString("objectId");
          if (!oid) {
            send_reply(msg.client, msg.id, base::DictValue().Set("node", base::DictValue().Set("backendNodeId", 100).Set("nodeName", "SPAN")));
          } else {
            int idx = std::stoi(oid->substr(4));
            if (idx == error_idx) {
              send_err(msg.client, msg.id, "node-" + std::to_string(idx) + "-failed");
            } else {
              std::string tag = (doc_listener && idx == listener_idx) ? "BODY" : "DIV";
              send_reply(msg.client, msg.id, base::DictValue().Set("node", base::DictValue().Set("backendNodeId", 200 + idx).Set("nodeName", tag)));
            }
          }
        } else if (msg.method == "Page.createIsolatedWorld") {
          send_reply(msg.client, msg.id, base::DictValue().Set("executionContextId", 7));
        } else if (msg.method == "DOM.resolveNode") {
          std::optional<int> bid = msg.params.FindInt("backendNodeId");
          if (bid && *bid == 100) {
            send_reply(msg.client, msg.id, base::DictValue().Set("object", base::DictValue().Set("objectId", "hit-obj")));
          } else {
            int idx = bid.value_or(200) - 200;
            send_reply(msg.client, msg.id, base::DictValue().Set("object", base::DictValue().Set("objectId", "main-" + std::to_string(idx))));
          }
        } else if (msg.method == "Runtime.callFunctionOn") {
          send_reply(msg.client, msg.id, base::DictValue().Set("result", base::DictValue().Set("objectId", "arr-obj")));
        } else if (msg.method == "Runtime.getProperties") {
          base::ListValue props;
          for (int i = 0; i < ancestor_count; ++i) {
            props.Append(base::DictValue().Set("value", base::DictValue().Set("objectId", "anc-" + std::to_string(i))));
          }
          send_reply(msg.client, msg.id, base::DictValue().Set("result", std::move(props)));
        } else if (msg.method == "DOMDebugger.getEventListeners") {
          const std::string* oid = msg.params.FindString("objectId");
          int idx = std::stoi(oid->substr(5));
          base::ListValue list;
          if (idx == listener_idx) {
            list.Append(base::DictValue().Set("type", "click"));
          }
          send_reply(msg.client, msg.id, base::DictValue().Set("listeners", std::move(list)));
        }
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
    return std::tuple{std::move(outcome), batches, max_batch};
  };

  {
    auto [res, batches, max_batch] = run_probe(31, -1, false, 32);
    CHECK(res.has_value());
    CHECK(res->FindBool("hasClickListener").value_or(false));
    CHECK(res->FindInt("ancestorsChecked").value_or(0) == 32);
    CHECK(max_batch == 4);
    CHECK(batches == 8 + 3 * 8);
  }
  {
    auto [res, batches, max_batch] = run_probe(0, -1, false, 16);
    CHECK(res.has_value());
    CHECK(res->FindBool("hasClickListener").value_or(false));
    CHECK(res->FindDict("listener")->FindInt("depth") == 0);
    CHECK(res->FindInt("ancestorsChecked").value_or(0) == 1);
    CHECK(ancestor_commands["DOM.describeNode"] <= 4);
    CHECK(ancestor_commands["DOM.resolveNode"] <= 4);
    CHECK(ancestor_commands["DOMDebugger.getEventListeners"] <= 4);
  }
  {
    auto [res, batches, max_batch] = run_probe(10, -1, false, 16);
    CHECK(res.has_value());
    CHECK(res->FindBool("hasClickListener").value_or(false));
    CHECK(res->FindDict("listener")->FindInt("depth") == 10);
    CHECK(res->FindDict("listener")->FindInt("backendNodeId") == 210);
    CHECK(res->FindInt("ancestorsChecked").value_or(0) == 11);
    CHECK(max_batch == 4);
    CHECK(ancestor_commands["DOM.describeNode"] == 12);
    CHECK(ancestor_commands["DOM.resolveNode"] == 12);
    CHECK(ancestor_commands["DOMDebugger.getEventListeners"] == 12);
  }
  {
    auto [res, batches, max_batch] = run_probe(-1, -1, false, 6);
    CHECK(res.has_value());
    CHECK(!res->FindBool("hasClickListener").value_or(true));
    CHECK(res->FindInt("ancestorsChecked").value_or(0) == 6);
    CHECK(ancestor_commands["DOMDebugger.getEventListeners"] == 6);
  }
  {
    auto [res, batches, max_batch] = run_probe(3, 5, false, 32);
    CHECK(res.has_value());
    CHECK(res->FindBool("hasClickListener").value_or(false));
    CHECK(res->FindInt("ancestorsChecked").value_or(0) == 4);
    CHECK(ancestor_commands["DOM.describeNode"] == 4);
  }
  {
    auto [res, batches, max_batch] = run_probe(4, 2, false, 32);
    CHECK(!res.has_value());
    CHECK(res.error().find("node-2-failed") != std::string::npos);
  }
  {
    auto [res, batches, max_batch] = run_probe(20, -1, true, 32);
    CHECK(res.has_value());
    CHECK(!res->FindBool("hasClickListener").value_or(true));
    CHECK(res->FindBool("delegated").value_or(false));
    CHECK(res->FindDict("delegatedTo") != nullptr);
  }
  {
    queue.clear();
    base::expected<base::DictValue, std::string> early_outcome = base::unexpected(std::string("unset"));
    auto cancel = ardia::StartHitProbe(
        &wc, 10.0, 20.0, std::nullopt,
        base::BindOnce([&](base::expected<base::DictValue, std::string> res) {
          early_outcome = std::move(res);
        }));
    while (!queue.empty()) {
      auto batch = std::move(queue);
      queue.clear();
      bool is_listeners = !batch.empty() && batch[0].method == "DOMDebugger.getEventListeners";
      if (is_listeners) {
        CHECK(batch.size() == 4);
        for (int i = 0; i < 3; ++i) {
          base::ListValue list;
          if (i == 2) list.Append(base::DictValue().Set("type", "click"));
          send_reply(batch[i].client, batch[i].id, base::DictValue().Set("listeners", std::move(list)));
        }
        break;
      }
      for (auto& msg : batch) {
        if (msg.method == "Page.getLayoutMetrics") {
          send_reply(msg.client, msg.id, base::DictValue().Set("cssVisualViewport", base::DictValue().Set("pageX", 0.0).Set("pageY", 0.0)));
        } else if (msg.method == "DOM.getNodeForLocation") {
          send_reply(msg.client, msg.id, base::DictValue().Set("backendNodeId", 100).Set("frameId", "MAIN"));
        } else if (msg.method == "DOM.describeNode") {
          const std::string* oid = msg.params.FindString("objectId");
          if (!oid) {
            send_reply(msg.client, msg.id, base::DictValue().Set("node", base::DictValue().Set("backendNodeId", 100).Set("nodeName", "SPAN")));
          } else {
            int idx = std::stoi(oid->substr(4));
            send_reply(msg.client, msg.id, base::DictValue().Set("node", base::DictValue().Set("backendNodeId", 200 + idx).Set("nodeName", "DIV")));
          }
        } else if (msg.method == "Page.createIsolatedWorld") {
          send_reply(msg.client, msg.id, base::DictValue().Set("executionContextId", 7));
        } else if (msg.method == "DOM.resolveNode") {
          std::optional<int> bid = msg.params.FindInt("backendNodeId");
          if (bid && *bid == 100) {
            send_reply(msg.client, msg.id, base::DictValue().Set("object", base::DictValue().Set("objectId", "hit-obj")));
          } else {
            int idx = bid.value_or(200) - 200;
            send_reply(msg.client, msg.id, base::DictValue().Set("object", base::DictValue().Set("objectId", "main-" + std::to_string(idx))));
          }
        } else if (msg.method == "Runtime.callFunctionOn") {
          send_reply(msg.client, msg.id, base::DictValue().Set("result", base::DictValue().Set("objectId", "arr-obj")));
        } else if (msg.method == "Runtime.getProperties") {
          base::ListValue props;
          for (int i = 0; i < 32; ++i) {
            props.Append(base::DictValue().Set("value", base::DictValue().Set("objectId", "anc-" + std::to_string(i))));
          }
          send_reply(msg.client, msg.id, base::DictValue().Set("result", std::move(props)));
        }
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
    CHECK(early_outcome.has_value());
    CHECK(early_outcome->FindBool("hasClickListener").value_or(false));
    CHECK(early_outcome->FindInt("ancestorsChecked").value_or(0) == 3);
  }
  content::DevToolsAgentHost::g_instance = nullptr;
}

void TestTabOpQuickRecheckAndWarmProbePool() {
  ardia::ReleaseAllPooledTabProbes();
  ardia::g_cdp_attach_count = 0;
  ardia::g_cdp_detach_count = 0;

  content::RenderFrameHost main_rfh;
  main_rfh.token = "MAIN";
  ardia::g_rfh_by_token_main = &main_rfh;
  content::WebContents wc;
  wc.main_frame = &main_rfh;
  ardia::FakeCdpState cdp_state;
  ardia::g_cdp = &cdp_state;
  ardia::g_occlusion_candidates.clear();

  int tree_reads = 0;
  int hit_dom = 10;
  bool show_modal = false;
  bool fail_ax_disable = false;
  std::set<std::string> disabled_ax_sessions;
  double page_y = 0.0;
  std::vector<int> location_ys;
  bool ax_removed = false;
  bool ax_ignored = false;
  std::vector<base::DictValue> partial_reads;
  auto respond_cdp = [&](const std::string& method, const base::DictValue& params,
                         const std::string& session) -> ardia::CdpResult {
    if (method == "Target.setAutoAttach") return base::DictValue();
    if (method == "Accessibility.disable") {
      disabled_ax_sessions.insert(session);
      if (fail_ax_disable) return base::unexpected(std::string("disable failed"));
      return base::DictValue();
    }
    if (method == "Accessibility.getFullAXTree") {
      ++tree_reads;
      base::ListValue rprops;
      rprops.Append(MakeAxProp("url", base::Value("https://example.test/")));
      base::ListValue ch;
      if (!ax_removed) ch.Append("2");
      if (show_modal) ch.Append("3");
      base::ListValue nodes;
      nodes.Append(MakeAxNode(1, -1, 1, "RootWebArea", "Root", std::move(rprops), std::move(ch)));
      if (!ax_removed) nodes.Append(MakeAxNode(2, 1, 10, "button", "Save", base::ListValue(), base::ListValue()));
      if (show_modal) {
        base::ListValue dprops;
        dprops.Append(MakeAxProp("modal", base::Value(true)));
        nodes.Append(MakeAxNode(3, 1, 30, "dialog", "Confirm", std::move(dprops), base::ListValue()));
      }
      return base::DictValue().Set("nodes", std::move(nodes));
    }
    if (method == "DOMSnapshot.captureSnapshot") {
      base::ListValue strings;
      strings.Append("MAIN").Append("https://example.test/").Append("#document").Append("BUTTON").Append("DIALOG");
      base::DictValue layout;
      base::ListValue node_idx;
      node_idx.Append(0).Append(1);
      base::ListValue bounds;
      bounds.Append(base::ListValue().Append(0.0).Append(0.0).Append(800.0).Append(600.0))
            .Append(base::ListValue().Append(20.0).Append(20.0).Append(80.0).Append(30.0));
      base::ListValue bnodes;
      bnodes.Append(1).Append(10);
      base::ListValue nnames;
      nnames.Append(2).Append(3);
      base::ListValue attrs;
      attrs.Append(base::ListValue()).Append(base::ListValue());
      if (show_modal) {
        node_idx.Append(2);
        bounds.Append(base::ListValue().Append(200.0).Append(200.0).Append(300.0).Append(200.0));
        bnodes.Append(30);
        nnames.Append(4);
        attrs.Append(base::ListValue());
      }
      layout.Set("nodeIndex", std::move(node_idx));
      layout.Set("bounds", std::move(bounds));
      base::DictValue nodes;
      nodes.Set("backendNodeId", std::move(bnodes));
      nodes.Set("nodeName", std::move(nnames));
      nodes.Set("attributes", std::move(attrs));
      base::DictValue doc;
      doc.Set("frameId", 0).Set("documentURL", 1).Set("scrollOffsetX", 0.0).Set("scrollOffsetY", 0.0).Set("contentWidth", 800.0).Set("contentHeight", 600.0).Set("nodes", std::move(nodes)).Set("layout", std::move(layout));
      return base::DictValue().Set("documents", base::ListValue().Append(std::move(doc))).Set("strings", std::move(strings));
    }
    if (method == "Accessibility.getPartialAXTree") {
      partial_reads.push_back(params.Clone());
      const int dom = params.FindInt("backendNodeId").value_or(0);
      base::DictValue node = MakeAxNode(2, 1, dom, ax_removed || ax_ignored ? "none" : "button", "Save", base::ListValue(), base::ListValue());
      if (ax_removed || ax_ignored) node.Set("ignored", true);
      return base::DictValue().Set("nodes", base::ListValue().Append(std::move(node)));
    }
    if (method == "Page.getLayoutMetrics") {
      return base::DictValue().Set(
          "cssVisualViewport",
          base::DictValue()
              .Set("pageX", 0.0)
              .Set("pageY", page_y)
              .Set("clientWidth", 800.0)
              .Set("clientHeight", 600.0));
    }
    if (method == "DOM.getNodeForLocation") {
      location_ys.push_back(params.FindInt("y").value_or(-1));
      return base::DictValue().Set("backendNodeId", hit_dom).Set("frameId", "MAIN");
    }
    if (method == "Input.dispatchMouseEvent") {
      return base::DictValue();
    }
    if (method == "DOM.scrollIntoViewIfNeeded") {
      return base::DictValue();
    }
    return base::DictValue();
  };

  auto pump = [&]() {
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
  };

  {
    bool done = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kSnapshot;
    args.occlusion = false;
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue) { done = true; };
    ardia::StartTabOp(&wc, args, std::move(reply));
    pump();
    CHECK(done);
    CHECK(ardia::g_cdp_attach_count == 1);
    CHECK(ardia::g_cdp_detach_count == 0);
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    ardia::g_resolve_item = 1;
    bool clicked = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) { clicked = out.FindBool("clicked").value_or(false); };
    ardia::StartTabOp(&wc, args, std::move(reply));
    pump();
    CHECK(clicked);
    CHECK(ardia::g_cdp_attach_count == 1);
    CHECK(tree_reads == 1);
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    ardia::g_resolve_item = 1;
    bool clicked = true;
    std::string reason;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) {
      clicked = out.FindBool("clicked").value_or(true);
      const std::string* r = out.FindString("reason");
      if (r) reason = *r;
    };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.method == "Input.dispatchMouseEvent" &&
              s.params.FindString("type") &&
              *s.params.FindString("type") == "mouseMoved") {
            hit_dom = 999;
          }
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(!clicked && reason == "moved");
    CHECK(tree_reads == 2);
  }

  {
    content::NavigationHandle nav;
    nav.committed = true;
    nav.same_doc = false;
    nav.primary_main = true;
    wc.NotifyDidFinishNavigation(&nav);
    CHECK(ardia::g_cdp_detach_count == 1);
  }

  {
    bool done = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kSnapshot;
    args.occlusion = false;
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue) { done = true; };
    ardia::StartTabOp(&wc, args, std::move(reply));
    pump();
    CHECK(done);
    CHECK(ardia::g_cdp_attach_count == 2);
    CHECK(ardia::g_cdp_detach_count == 1);
    ardia::g_any_frame_refused = true;
    ardia::TriggerAllPolicyWatches();
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(ardia::g_cdp_detach_count == 2);
    ardia::g_any_frame_refused = false;
  }

  {
    ardia::g_resolve_item = -1;
    std::string fail_err;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e99";
    ardia::Reply reply;
    reply.on_err = [&](std::string e) { fail_err = std::move(e); };
    ardia::StartTabOp(&wc, args, std::move(reply));
    pump();
    CHECK(fail_err == "stale");
    CHECK(ardia::g_cdp_attach_count == 3);
    CHECK(ardia::g_cdp_detach_count == 3);
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    ardia::g_resolve_item = 1;
    bool clicked = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) { clicked = out.FindBool("clicked").value_or(false); };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    bool sent_attach = false;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (!sent_attach && s.method == "Input.dispatchMouseEvent" &&
              s.params.FindString("type") &&
              *s.params.FindString("type") == "mouseMoved") {
            sent_attach = true;
            base::DictValue attach_params;
            attach_params.Set("sessionId", "S_HOVER")
                .Set("targetInfo", base::DictValue().Set("targetId", "T_HOVER").Set("type", "iframe"));
            cdp_state.event_sink.Run("Target.attachedToTarget", std::move(attach_params), "", 10);
          }
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(clicked);
    CHECK(tree_reads == 2);
    CHECK(disabled_ax_sessions.count("") == 1);
    CHECK(disabled_ax_sessions.count("S_HOVER") == 1);
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    show_modal = false;
    bool clicked = true;
    std::string reason;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.point = gfx::PointF(40.0f, 30.0f);
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) {
      clicked = out.FindBool("clicked").value_or(true);
      const std::string* r = out.FindString("reason");
      if (r) reason = *r;
    };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.method == "Input.dispatchMouseEvent" &&
              s.params.FindString("type") &&
              *s.params.FindString("type") == "mouseMoved") {
            show_modal = true;
          }
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(!clicked && reason == "moved");
    CHECK(tree_reads == 2);
    show_modal = false;
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    ardia::g_resolve_item = 1;
    bool clicked = false;
    bool saw_mouse_moved = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) { clicked = out.FindBool("clicked").value_or(false); };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.method == "Input.dispatchMouseEvent" &&
              s.params.FindString("type") &&
              *s.params.FindString("type") == "mouseMoved") {
            saw_mouse_moved = true;
          }
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        if (saw_mouse_moved) {
          base::OneShotTimer::AdvanceAndRun(base::Milliseconds(50));
          saw_mouse_moved = false;
        } else {
          for (auto& cb : cbs) std::move(cb).Run(true);
        }
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(clicked);
    CHECK(tree_reads == 2);
  }

  {
    tree_reads = 0;
    hit_dom = 10;
    page_y = 0.0;
    location_ys.clear();
    ardia::g_resolve_item = 1;
    bool clicked = false;
    bool scrolled = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) { clicked = out.FindBool("clicked").value_or(false); };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
          if (!scrolled && s.method == "Page.getLayoutMetrics") {
            scrolled = true;
            page_y = 100.0;
          }
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(clicked);
    CHECK(tree_reads == 1);
    CHECK(location_ys.size() == 2);
    for (int y : location_ys) CHECK(y >= 100);
    page_y = 0.0;
  }

  for (const bool removed : {true, false}) {
    tree_reads = 0;
    hit_dom = 10;
    ardia::g_resolve_item = 1;
    partial_reads.clear();
    const uint64_t fallbacks_before = ardia::CliCounts().quick_recheck_fallbacks;
    const uint64_t quick_before = ardia::CliCounts().quick_rechecks;
    bool clicked = true;
    std::string reason;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kClick;
    args.ref = "e1";
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue out) {
      clicked = out.FindBool("clicked").value_or(true);
      const std::string* r = out.FindString("reason");
      if (r) reason = *r;
    };
    ardia::StartTabOp(&wc, args, std::move(reply));
    int guard = 0;
    while (!cdp_state.sent.empty() || !main_rfh.visual_callbacks.empty()) {
      CHECK(++guard < 200);
      if (!cdp_state.sent.empty()) {
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.method == "Input.dispatchMouseEvent" &&
              s.params.FindString("type") &&
              *s.params.FindString("type") == "mouseMoved") {
            ax_removed = removed;
            ax_ignored = !removed;
          }
          if (s.done) std::move(s.done).Run(respond_cdp(s.method, s.params, s.session));
        }
      }
      if (!main_rfh.visual_callbacks.empty()) {
        auto cbs = std::move(main_rfh.visual_callbacks);
        main_rfh.visual_callbacks.clear();
        for (auto& cb : cbs) std::move(cb).Run(true);
      }
    }
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(partial_reads.size() == 1);
    CHECK(partial_reads[0].FindInt("backendNodeId") == 10);
    CHECK(partial_reads[0].FindBool("fetchRelatives") == false);
    CHECK(tree_reads == 2);
    CHECK(ardia::CliCounts().quick_recheck_fallbacks == fallbacks_before + 1);
    CHECK(ardia::CliCounts().quick_rechecks == quick_before);
    if (removed) {
      CHECK(!clicked && reason == "moved");
    }
    ax_removed = false;
    ax_ignored = false;
  }

  {
    const int detaches_before = ardia::g_cdp_detach_count;
    fail_ax_disable = true;
    bool done = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kSnapshot;
    args.occlusion = false;
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue) { done = true; };
    ardia::StartTabOp(&wc, args, std::move(reply));
    pump();
    CHECK(done);
    CHECK(ardia::g_cdp_detach_count == detaches_before + 1);
    fail_ax_disable = false;
  }

  ardia::ReleaseAllPooledTabProbes();
  base::OneShotTimer::ClearAll();
  ardia::g_cdp = nullptr;
  ardia::g_rfh_by_token_main = nullptr;
}

void TestEventDrivenSessionWakeupAndSettleWorldCache() {
  base::OneShotTimer::ClearAll();
  base::TimeTicks::MockNow() = base::TimeTicks();

  {
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;

    content::RenderFrameHost main_rfh;
    main_rfh.token = "MAIN_EV";
    content::RenderFrameHost child_a;
    child_a.token = "CHILD_A";
    child_a.parent = &main_rfh;
    child_a.cross_process = true;
    content::RenderFrameHost child_b;
    child_b.token = "CHILD_B";
    child_b.parent = &main_rfh;
    child_b.cross_process = true;
    main_rfh.children.push_back(&child_a);
    main_rfh.children.push_back(&child_b);

    content::WebContents wc;
    wc.main_frame = &main_rfh;

    bool got_snapshot = false;
    ardia::TabOpArgs args;
    args.kind = ardia::TabOpKind::kSnapshot;
    args.occlusion = false;
    ardia::Reply reply;
    reply.on_ok = [&](base::DictValue) {
      got_snapshot = true;
    };
    reply.on_err = [&](std::string e) {
      std::fprintf(stderr, "TabOp snapshot failed: %s\n", e.c_str());
      CHECK(false);
    };
    ardia::StartTabOp(&wc, args, std::move(reply));
    CHECK(cdp_state.event_sink);
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Target.setAutoAttach");
    auto auto_attach = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(auto_attach.done).Run(base::DictValue());
    CHECK(cdp_state.sent.empty());

    base::DictValue attach_a;
    attach_a.Set("sessionId", "SID_A")
        .Set("targetInfo",
             base::DictValue().Set("targetId", "CHILD_A").Set("type", "iframe"));
    cdp_state.event_sink.Run("Target.attachedToTarget", std::move(attach_a), "",
                             10);
    for (const auto& s : cdp_state.sent) {
      CHECK(s.method != "Accessibility.getFullAXTree");
      CHECK(s.method != "Page.getLayoutMetrics");
    }
    cdp_state.sent.clear();

    base::DictValue attach_b;
    attach_b.Set("sessionId", "SID_B")
        .Set("targetInfo",
             base::DictValue().Set("targetId", "CHILD_B").Set("type", "iframe"));
    cdp_state.event_sink.Run("Target.attachedToTarget", std::move(attach_b), "",
                             10);
    bool began_on_b = false;
    for (const auto& s : cdp_state.sent) {
      if (s.method == "Accessibility.getFullAXTree") {
        began_on_b = true;
      }
    }
    CHECK(began_on_b);

    int ax_reads = 0;
    bool saw_a = false;
    bool saw_b = false;
    auto drain_read = [&]() {
      int guard = 0;
      while (!cdp_state.sent.empty()) {
        CHECK(++guard < 100);
        auto batch = std::move(cdp_state.sent);
        cdp_state.sent.clear();
        for (auto& s : batch) {
          if (s.method == "Accessibility.getFullAXTree") {
            ++ax_reads;
            if (s.session == "SID_A") saw_a = true;
            if (s.session == "SID_B") saw_b = true;
            if (s.done) {
              base::ListValue rprops;
              rprops.Append(MakeAxProp("url", base::Value("https://example.test/")));
              base::ListValue ch;
              ch.Append("2");
              base::ListValue nodes;
              nodes.Append(MakeAxNode(1, -1, 1, "RootWebArea", "Root",
                                      std::move(rprops), std::move(ch)));
              nodes.Append(MakeAxNode(2, 1, 10, "button", "Go",
                                      base::ListValue(), base::ListValue()));
              std::move(s.done).Run(
                  base::DictValue().Set("nodes", std::move(nodes)));
            }
          } else if (s.method == "Page.getLayoutMetrics") {
            if (s.done) {
              std::move(s.done).Run(base::DictValue().Set(
                  "cssVisualViewport",
                  base::DictValue()
                      .Set("pageX", 0.0)
                      .Set("pageY", 0.0)
                      .Set("clientWidth", 1000.0)
                      .Set("clientHeight", 800.0)));
            }
          } else if (s.method == "DOMSnapshot.captureSnapshot") {
            if (s.done) {
              const std::string frame_tok =
                  s.session == "SID_A"   ? "CHILD_A"
                  : s.session == "SID_B" ? "CHILD_B"
                                         : "MAIN_EV";
              base::ListValue strings;
              strings.Append(frame_tok)
                  .Append("https://example.test/")
                  .Append("#document")
                  .Append("BUTTON");
              base::DictValue layout;
              layout.Set("nodeIndex", base::ListValue().Append(0).Append(1));
              layout.Set(
                  "bounds",
                  base::ListValue()
                      .Append(base::ListValue()
                                  .Append(0.0)
                                  .Append(0.0)
                                  .Append(1000.0)
                                  .Append(800.0))
                      .Append(base::ListValue()
                                  .Append(10.0)
                                  .Append(10.0)
                                  .Append(80.0)
                                  .Append(30.0)));
              base::DictValue nodes;
              nodes.Set("backendNodeId", base::ListValue().Append(1).Append(10));
              nodes.Set("nodeName", base::ListValue().Append(2).Append(3));
              nodes.Set("attributes",
                        base::ListValue()
                            .Append(base::ListValue())
                            .Append(base::ListValue()));
              base::DictValue doc;
              doc.Set("frameId", 0)
                  .Set("documentURL", 1)
                  .Set("scrollOffsetX", 0.0)
                  .Set("scrollOffsetY", 0.0)
                  .Set("contentWidth", 1000.0)
                  .Set("contentHeight", 800.0)
                  .Set("nodes", std::move(nodes))
                  .Set("layout", std::move(layout));
              std::move(s.done).Run(
                  base::DictValue()
                      .Set("documents", base::ListValue().Append(std::move(doc)))
                      .Set("strings", std::move(strings)));
            }
          } else if (s.method == "DOM.getFrameOwner") {
            if (s.done) {
              std::move(s.done).Run(base::DictValue().Set("backendNodeId", 2));
            }
          } else if (s.done) {
            std::move(s.done).Run(base::DictValue());
          }
        }
      }
    };

    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(50));
    drain_read();
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(got_snapshot);
    CHECK(saw_a);
    CHECK(saw_b);
    CHECK(ax_reads == 3);
    base::OneShotTimer::ClearAll();
  }

  {
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::RenderFrameHost main_rfh;
    main_rfh.token = "F_PARKED_OK";
    content::WebContents wc;
    wc.main_frame = &main_rfh;
    ardia::StubTab() = &wc;

    bool settled_ok = false;
    ardia::ArgsCall call;
    call.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", true).Set("frame", false);
    call.reply_.on_ok = [&](base::DictValue out) {
      settled_ok = out.FindBool("settled").value_or(false);
    };
    ac_cli_wait_settled(call);
    CHECK(cdp_state.sent.size() == 3);
    auto net_on = std::move(cdp_state.sent[1]);
    auto warm_world = std::move(cdp_state.sent[2]);
    cdp_state.sent.clear();
    std::move(net_on.done).Run(base::DictValue());
    CHECK(cdp_state.sent.empty());
    std::move(warm_world.done).Run(base::DictValue().Set("executionContextId", 77));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 77);
    auto ev_ok = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_ok.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(settled_ok);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::RenderFrameHost main_rfh;
    main_rfh.token = "F_NAV_PARKED";
    content::WebContents wc;
    wc.main_frame = &main_rfh;
    ardia::StubTab() = &wc;

    bool settled_ok = false;
    ardia::ArgsCall call;
    call.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", true).Set("frame", false);
    call.reply_.on_ok = [&](base::DictValue out) {
      settled_ok = out.FindBool("settled").value_or(false);
    };
    ac_cli_wait_settled(call);
    CHECK(cdp_state.sent.size() == 3);
    auto net_on = std::move(cdp_state.sent[1]);
    auto warm_world = std::move(cdp_state.sent[2]);
    cdp_state.sent.clear();
    std::move(net_on.done).Run(base::DictValue());
    CHECK(cdp_state.sent.empty());

    content::NavigationHandle sub_nav;
    sub_nav.id = 91;
    sub_nav.committed = true;
    sub_nav.same_doc = false;
    sub_nav.primary_main = false;
    wc.NotifyDidFinishNavigation(&sub_nav);
    CHECK(cdp_state.sent.empty());

    content::NavigationHandle main_nav;
    main_nav.id = 92;
    main_nav.committed = true;
    main_nav.same_doc = false;
    main_nav.primary_main = true;
    wc.NotifyDidFinishNavigation(&main_nav);
    CHECK(cdp_state.sent.empty());

    std::move(warm_world.done).Run(base::DictValue().Set("executionContextId", 11));
    CHECK(cdp_state.sent.empty());

    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(16));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Page.createIsolatedWorld");
    auto fresh_world = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();

    std::move(fresh_world.done).Run(base::DictValue().Set("executionContextId", 88));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 88);
    auto ev_old_doc = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();

    content::NavigationHandle eval_nav;
    eval_nav.id = 93;
    eval_nav.committed = true;
    eval_nav.same_doc = false;
    eval_nav.primary_main = true;
    wc.NotifyDidFinishNavigation(&eval_nav);

    std::move(ev_old_doc.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(!settled_ok);

    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(16));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Page.createIsolatedWorld");
    auto new_doc_world = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(new_doc_world.done).Run(base::DictValue().Set("executionContextId", 95));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 95);
    auto ev_ok = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_ok.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(settled_ok);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::RenderFrameHost main_rfh;
    main_rfh.token = "F_WARM_FAIL_AND_TIMEOUT";
    content::WebContents wc;
    wc.main_frame = &main_rfh;
    ardia::StubTab() = &wc;

    bool settled_ok = false;
    ardia::ArgsCall call;
    call.args_.Set("tab", 1).Set("quietMs", 200).Set("idle", true).Set("frame", false);
    call.reply_.on_ok = [&](base::DictValue out) {
      settled_ok = out.FindBool("settled").value_or(false);
    };
    ac_cli_wait_settled(call);
    CHECK(cdp_state.sent.size() == 3);
    auto net_on = std::move(cdp_state.sent[1]);
    auto warm_world = std::move(cdp_state.sent[2]);
    cdp_state.sent.clear();
    std::move(net_on.done).Run(base::DictValue());
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(200));
    CHECK(cdp_state.sent.empty());

    std::move(warm_world.done).Run(base::unexpected<std::string>("early fail"));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Page.createIsolatedWorld");
    auto retry_world = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(retry_world.done).Run(base::DictValue().Set("executionContextId", 55));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 55);
    auto ev_ok = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_ok.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(settled_ok);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }

  {
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::RenderFrameHost main_rfh;
    main_rfh.token = "F_CACHE_FALLBACK_AND_TIMEOUT";
    content::WebContents wc;
    wc.main_frame = &main_rfh;
    ardia::StubTab() = &wc;

    bool settled_ok = false;
    ardia::ArgsCall call;
    call.args_.Set("tab", 1).Set("quietMs", 0).Set("idle", true).Set("frame", false);
    call.reply_.on_ok = [&](base::DictValue out) {
      settled_ok = out.FindBool("settled").value_or(false);
    };
    ac_cli_wait_settled(call);
    CHECK(cdp_state.sent.size() == 3);
    auto net_on = std::move(cdp_state.sent[1]);
    auto warm_world = std::move(cdp_state.sent[2]);
    cdp_state.sent.clear();
    std::move(warm_world.done).Run(base::DictValue().Set("executionContextId", 42));
    std::move(net_on.done).Run(base::DictValue());
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 42);
    auto ev_timeout = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_timeout.done).Run(base::unexpected<std::string>("timed out"));
    CHECK(cdp_state.sent.empty());
    base::OneShotTimer::AdvanceAndRun(base::Milliseconds(16));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 42);
    auto ev_stale = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_stale.done).Run(base::unexpected<std::string>("context gone"));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Page.createIsolatedWorld");
    auto fresh_world = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(fresh_world.done).Run(base::DictValue().Set("executionContextId", 99));
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Runtime.evaluate");
    CHECK(cdp_state.sent[0].params.FindInt("contextId") == 99);
    auto ev_ok = std::move(cdp_state.sent[0]);
    cdp_state.sent.clear();
    std::move(ev_ok.done).Run(base::DictValue().Set("result", base::DictValue().Set("value", false)));
    CHECK(settled_ok);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
  }
}

void TestProbePoolDropsAfterFailedDisable() {
  {
    ardia::ReleaseAllPooledTabProbes();
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::RenderFrameHost main_rfh;
    main_rfh.token = "MAIN_W18_PROBE";
    content::WebContents wc;
    wc.main_frame = &main_rfh;

    auto session = ardia::CdpSession::Attach(&wc, ardia::CdpAccess{}, nullptr);
    CHECK(session != nullptr);
    ardia::PutPooledTabProbe(&wc, std::move(session), {});
    CHECK(cdp_state.sent.size() == 1);
    CHECK(cdp_state.sent[0].method == "Accessibility.disable");
    auto disable_cb = std::move(cdp_state.sent[0].done);
    cdp_state.sent.clear();
    std::move(disable_cb).Run(base::unexpected(std::string("disable boom")));

    auto leased = ardia::TakePooledTabProbe(&wc);
    CHECK(leased.probe == nullptr);
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
    ardia::g_cdp = nullptr;
  }

  {
    ardia::ReleaseAllPooledTabProbes();
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::WebContents wc;
    const int detaches = ardia::g_cdp_detach_count;
    ardia::PutPooledTabProbe(&wc, ardia::CdpSession::Attach(&wc, ardia::CdpAccess{}, nullptr), {});
    CHECK(cdp_state.sent.size() == 1);
    auto late_disable = std::move(cdp_state.sent[0].done);
    cdp_state.sent.clear();
    CHECK(ardia::TakePooledTabProbe(&wc).probe == nullptr);
    CHECK(ardia::g_cdp_detach_count == detaches);
    std::move(late_disable).Run(base::unexpected(std::string("late disable boom")));
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    CHECK(ardia::g_cdp_detach_count == detaches + 1);
    CHECK(ardia::TakePooledTabProbe(&wc).probe == nullptr);
    base::OneShotTimer::ClearAll();
    ardia::g_cdp = nullptr;
  }

  {
    ardia::ReleaseAllPooledTabProbes();
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::WebContents wc;
    const int detaches = ardia::g_cdp_detach_count;
    ardia::TabProbeTargets targets;
    targets.children["T1"] = "S1";
    targets.parents["S1"] = "";
    ardia::PutPooledTabProbe(&wc, ardia::CdpSession::Attach(&wc, ardia::CdpAccess{}, nullptr), std::move(targets));
    CHECK(cdp_state.sent.size() == 2);
    auto disables = std::move(cdp_state.sent);
    cdp_state.sent.clear();
    CHECK(ardia::TakePooledTabProbe(&wc).probe == nullptr);
    std::move(disables[0].done).Run(base::DictValue());
    CHECK(ardia::TakePooledTabProbe(&wc).probe == nullptr);
    std::move(disables[1].done).Run(base::DictValue());
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    ardia::LeasedProbe leased = ardia::TakePooledTabProbe(&wc);
    CHECK(leased.probe != nullptr);
    CHECK(leased.targets.children.size() == 1 && leased.targets.children["T1"] == "S1");
    CHECK(ardia::g_cdp_detach_count == detaches);
    leased.probe.reset();
    CHECK(ardia::g_cdp_detach_count == detaches + 1);
    base::OneShotTimer::ClearAll();
    ardia::g_cdp = nullptr;
  }
}

base::DictValue IframeAttached(const char* session, const char* target) {
  return base::DictValue()
      .Set("sessionId", session)
      .Set("targetInfo", base::DictValue().Set("targetId", target).Set("type", "iframe"));
}

void TestProbePoolPrunesNestedSessionsAndCapsWarmProbes() {
  {
    ardia::TabProbeTargets targets;
    CHECK(ardia::HandleTabTargetEvent(nullptr, targets, "", "Target.attachedToTarget", IframeAttached("S_PARENT", "T_PARENT")));
    CHECK(ardia::HandleTabTargetEvent(nullptr, targets, "S_PARENT", "Target.attachedToTarget", IframeAttached("S_GRAND", "T_GRAND")));
    CHECK(ardia::HandleTabTargetEvent(nullptr, targets, "S_GRAND", "Target.attachedToTarget", IframeAttached("S_GREAT", "T_GREAT")));
    CHECK(ardia::HandleTabTargetEvent(nullptr, targets, "", "Target.attachedToTarget", IframeAttached("S_SIBLING", "T_SIBLING")));
    CHECK(targets.children.size() == 4);
    CHECK(ardia::HandleTabTargetEvent(nullptr, targets, "", "Target.detachedFromTarget", base::DictValue().Set("sessionId", "S_PARENT")));
    CHECK(targets.children.size() == 1 && targets.children["T_SIBLING"] == "S_SIBLING");
    CHECK(targets.parents.size() == 1 && targets.parents.count("S_SIBLING") == 1);
    CHECK(!ardia::HandleTabTargetEvent(nullptr, targets, "", "Target.detachedFromTarget", base::DictValue().Set("sessionId", "S_GRAND")));
  }

  {
    ardia::ReleaseAllPooledTabProbes();
    ardia::FakeCdpState cdp_state;
    ardia::g_cdp = &cdp_state;
    content::WebContents wc;
    ardia::TabProbeTargets targets;
    ardia::HandleTabTargetEvent(nullptr, targets, "", "Target.attachedToTarget", IframeAttached("S_PARENT", "T_PARENT"));
    ardia::HandleTabTargetEvent(nullptr, targets, "S_PARENT", "Target.attachedToTarget", IframeAttached("S_GRAND", "T_GRAND"));
    ardia::PutPooledTabProbe(&wc, ardia::CdpSession::Attach(&wc, ardia::CdpAccess{}, nullptr), std::move(targets));
    CHECK(cdp_state.sent.size() == 3);
    CHECK(cdp_state.event_sink);
    cdp_state.event_sink.Run("Target.detachedFromTarget", base::DictValue().Set("sessionId", "S_PARENT"), "", 10);
    auto disables = std::move(cdp_state.sent);
    cdp_state.sent.clear();
    for (auto& disable : disables) std::move(disable.done).Run(base::DictValue());
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    ardia::LeasedProbe leased = ardia::TakePooledTabProbe(&wc);
    CHECK(leased.probe != nullptr);
    CHECK(leased.targets.children.empty());
    CHECK(leased.targets.parents.empty());
    base::OneShotTimer::ClearAll();
    ardia::g_cdp = nullptr;
  }

  {
    ardia::ReleaseAllPooledTabProbes();
    ardia::FakeCdpState cdp_state;
    cdp_state.sync_reply = true;
    cdp_state.responder = [](const std::string&, const base::DictValue&, const std::string&) -> ardia::CdpResult {
      return base::DictValue();
    };
    ardia::g_cdp = &cdp_state;
    std::vector<std::unique_ptr<content::WebContents>> tabs;
    for (int i = 0; i < 9; ++i) tabs.push_back(std::make_unique<content::WebContents>());
    auto put = [&](int i) {
      ardia::PutPooledTabProbe(tabs[i].get(), ardia::CdpSession::Attach(tabs[i].get(), ardia::CdpAccess{}, nullptr), {});
    };
    const int detaches = ardia::g_cdp_detach_count;
    for (int i = 0; i < 8; ++i) put(i);
    CHECK(ardia::g_cdp_detach_count == detaches);
    put(8);
    CHECK(ardia::g_cdp_detach_count == detaches + 1);
    CHECK(ardia::TakePooledTabProbe(tabs[0].get()).probe == nullptr);
    ardia::LeasedProbe second = ardia::TakePooledTabProbe(tabs[1].get());
    CHECK(second.probe != nullptr);
    ardia::PutPooledTabProbe(tabs[1].get(), std::move(second.probe), {});
    CHECK(ardia::g_cdp_detach_count == detaches + 1);
    put(0);
    CHECK(ardia::g_cdp_detach_count == detaches + 2);
    CHECK(ardia::TakePooledTabProbe(tabs[2].get()).probe == nullptr);
    CHECK(ardia::TakePooledTabProbe(tabs[1].get()).probe != nullptr);
    CHECK(ardia::TakePooledTabProbe(tabs[8].get()).probe != nullptr);
    tabs.clear();
    ardia::ReleaseAllPooledTabProbes();
    base::SequencedTaskRunner::GetCurrentDefault()->Drain();
    base::OneShotTimer::ClearAll();
    ardia::g_cdp = nullptr;
  }
}

}

int main() {
  TestPageModelAndBlocker();
  TestPageReaderParallelAndHitTester();
  TestParallelOcclusionBurst();
  TestSettleEventDriven();
  TestHitProbeParallelAncestors();
  TestTabOpQuickRecheckAndWarmProbePool();
  TestEventDrivenSessionWakeupAndSettleWorldCache();
  TestProbePoolDropsAfterFailedDisable();
  TestProbePoolPrunesNestedSessionsAndCapsWarmProbes();
  std::printf("cli fastpaths scenarios passed\n");
  return 0;
}
