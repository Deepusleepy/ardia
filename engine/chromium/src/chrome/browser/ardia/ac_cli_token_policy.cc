// Copyright 2026 Ardia. Apache-2.0.

#include "chrome/browser/ardia/ac_cli_token_policy.h"

#include <array>
#include <cstdint>
#include <limits>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <tuple>
#include <utility>
#include <vector>

#include "ardia/core/ac_content_hooks.h"
#include "ardia/core/ac_host_visibility.h"
#include "base/json/json_reader.h"
#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/json/json_writer.h"
#include "base/no_destructor.h"
#include "base/strings/strcat.h"
#include "base/values.h"
#include "build/build_config.h"
#include "chrome/browser/ardia/ac_cli_page_signals.h"
#include "chrome/browser/ardia/ac_cli_token_policy_internal.h"
#include "chrome/browser/devtools/devtools_availability_checker.h"
#include "chrome/browser/profiles/profile.h"
#include "content/public/browser/browser_context.h"
#include "content/public/browser/devtools_agent_host.h"
#include "content/public/browser/devtools_agent_host_client.h"
#include "content/public/browser/render_frame_host.h"
#include "content/public/browser/web_contents.h"
#include "url/gurl.h"

#if BUILDFLAG(IS_MAC)
#include "chrome/browser/ardia/ac_cli_lean_mode.h"
#endif

namespace ardia {
namespace cli_token_policy_internal {

namespace {

struct CountedDomain {
  std::string_view domain;
  std::string_view field;
};

constexpr std::array<CountedDomain, 12> kCountedDomains = {{
    {"Accessibility", "accessibility"},
    {"Ardia", "ardia"},
    {"Browser", "browser"},
    {"DOM", "dom"},
    {"Emulation", "emulation"},
    {"Fetch", "fetch"},
    {"Input", "input"},
    {"Network", "network"},
    {"Page", "page"},
    {"Runtime", "runtime"},
    {"Storage", "storage"},
    {"Target", "target"},
}};

constexpr size_t kOtherDomain = kCountedDomains.size();

std::array<uint64_t, kCountedDomains.size() + 1>& CommandTotals() {
  static std::array<uint64_t, kCountedDomains.size() + 1> totals = {};
  return totals;
}

std::string Refused(const std::string& method, std::string_view reason) {
  return base::StrCat(
      {"ardia: ", method, " ", reason, " isn't allowed for the ardia command"});
}

}

uint64_t& RefusedTotal() {
  static uint64_t refused = 0;
  return refused;
}

uint64_t& ClosedTotal() {
  static uint64_t closed = 0;
  return closed;
}

bool OffTheRecord(content::BrowserContext* context) {
  return !context || context->IsOffTheRecord();
}

namespace {

int ClampedCount(uint64_t count) {
  return count > static_cast<uint64_t>(std::numeric_limits<int>::max())
             ? std::numeric_limits<int>::max()
             : static_cast<int>(count);
}

}

std::string ErrorReply(int id,
                       const std::string& session,
                       int code,
                       const std::string& message) {
  base::DictValue error;
  error.Set("code", code);
  error.Set("message", message);
  base::DictValue reply;
  reply.Set("id", id);
  if (!session.empty()) {
    reply.Set("sessionId", session);
  }
  reply.Set("error", std::move(error));
  return base::WriteJson(reply).value_or("{}");
}

std::map<content::DevToolsAgentHostClient*, TokenClient*>& Registry() {
  static base::NoDestructor<
      std::map<content::DevToolsAgentHostClient*, TokenClient*>>
      registry;
  return *registry;
}

bool NeedsResponse(std::string_view method) {
  return method == "Target.getTargets" || method == "Target.getTargetInfo" ||
         method == "Target.createTarget" || method == "Tracing.start";
}

bool TargetIdRefused(const std::string* target_id) {
  return !target_id ||
         TokenTargetRefused(content::ArdiaDevToolsAgentHostForId(*target_id));
}

bool IsOffscreenTarget(const std::string* target_id) {
  content::DevToolsAgentHost* host =
      target_id ? content::ArdiaDevToolsAgentHostForId(*target_id) : nullptr;
  content::WebContents* contents = host ? host->GetWebContents() : nullptr;
  return contents && ardiacore::InAutomationWindow(contents);
}

void CountCommand(std::string_view method) {
  const std::string_view domain = method.substr(0, method.find('.'));
  for (size_t i = 0; i < kCountedDomains.size(); ++i) {
    if (kCountedDomains[i].domain == domain) {
      ++CommandTotals()[i];
      return;
    }
  }
  ++CommandTotals()[kOtherDomain];
}

TokenClient::TokenClient(content::DevToolsAgentHostClient* client,
                         content::DevToolsAgentHost* host,
                         std::string grant,
                         base::RepeatingCallback<bool()> still_live,
                         base::RepeatingClosure close)
    : client_(client),
      host_(host),
      grant_(std::move(grant)),
      still_live_(std::move(still_live)),
      close_(std::move(close)) {
  PrivateProfileEpoch();
  Registry()[client_] = this;
}

bool TokenClient::CheckLive() {
  if (closed_) {
    return false;
  }
  if (still_live_ && !still_live_.Run()) {
    Close();
    return false;
  }
  return true;
}

void TokenClient::Close() {
  if (closed_) {
    return;
  }
  closed_ = true;
  ++ClosedTotal();
  outstanding_.clear();
  running_.clear();
  lean_leases_.clear();
  if (close_) {
    close_.Run();
  }
}

bool TokenClient::OnBrowserTarget(const std::string& session) const {
  if (session.empty()) {
    return host_ &&
           host_->GetType() == content::DevToolsAgentHost::kTypeBrowser;
  }
  auto bound = targets_.find(session);
  content::DevToolsAgentHost* target =
      bound == targets_.end()
          ? nullptr
          : content::ArdiaDevToolsAgentHostForId(bound->second);
  return target &&
         target->GetType() == content::DevToolsAgentHost::kTypeBrowser;
}

std::optional<std::string_view> TokenClient::Refusal(
    const std::string& method,
    const std::string& session,
    const base::DictValue* params) const {
  if (method == "Target.sendMessageToTarget" ||
      method == "Target.exposeDevToolsProtocol" ||
      method == "Target.createBrowserContext" ||
      method == "Target.disposeBrowserContext" ||
      method == "Target.getBrowserContexts") {
    return "on a token connection";
  }
  if ((method == "Target.attachToTarget" ||
       method == "Target.setAutoAttach") &&
      (!params || !params->FindBool("flatten").value_or(false))) {
    return "without flatten";
  }
  if (params && params->Find("browserContextId")) {
    return "with browserContextId";
  }
  if (params && params->Find("targetId") &&
      TargetIdRefused(params->FindString("targetId"))) {
    return "on that target";
  }
  if (method == "Tracing.start" && AnyPrivateProfile()) {
    return "while a private window is open";
  }
  if (OnBrowserTarget(session) &&
      (method == "Fetch.enable" || method == "Security.enable" ||
       method == "Browser.setDownloadBehavior" ||
       method == "Browser.cancelDownload" ||
       method == "Browser.grantPermissions" ||
       method == "Browser.setPermission" ||
       method == "Browser.resetPermissions" ||
       method == "Storage.getCookies" || method == "Storage.setCookies" ||
       method == "Storage.clearCookies" ||
       method == "Network.getAllCookies" ||
       method == "Network.clearBrowserCookies")) {
    return "on the browser target";
  }
  return std::nullopt;
}

TokenClient::~TokenClient() {
  Registry().erase(client_);
}

bool TokenClient::FilterCommand(std::string& message, std::string* reply) {
  if (!CheckLive()) {
    *reply = ErrorReply(0, std::string(), kRefused,
                        "ardia: this connection's approval ended");
    return false;
  }
  std::optional<base::Value> parsed =
      base::JSONReader::Read(message, base::JSON_PARSE_RFC);
  if (!parsed || !parsed->is_dict()) {
    *reply = ErrorReply(0, std::string(), kParseError,
                        "ardia: a command must be a JSON object");
    return false;
  }
  base::DictValue& command = parsed->GetDict();
  const std::string* session_id = command.FindString("sessionId");
  const std::string session = session_id ? *session_id : std::string();
  std::optional<int> id = command.FindInt("id");
  const std::string* method = command.FindString("method");
  if (!id || !method || (command.Find("sessionId") && !session_id)) {
    *reply = ErrorReply(id.value_or(0), session, kInvalidRequest,
                        "ardia: a command needs an id and a method");
    return false;
  }
  for (auto [key, value] : command) {
    if (key != "id" && key != "method" && key != "params" &&
        key != "sessionId") {
      *reply = ErrorReply(*id, session, kInvalidRequest,
                          base::StrCat({"ardia: a command can't carry ", key}));
      return false;
    }
  }
  if (session_id && !targets_.contains(session)) {
    *reply = ErrorReply(*id, std::string(), kInvalidRequest,
                        "ardia: no attached session has that sessionId");
    return false;
  }
  if (command.Find("params") && !command.FindDict("params")) {
    *reply = ErrorReply(*id, session, kInvalidRequest,
                        "ardia: params must be an object");
    return false;
  }
  const std::pair<std::string, int> key(session, *id);
  if (outstanding_.contains(key)) {
    *reply = ErrorReply(*id, session, kInvalidRequest,
                        "ardia: a command with that id is still waiting for "
                        "its reply");
    return false;
  }
  if (outstanding_.size() >= kMaxPending) {
    *reply = ErrorReply(*id, session, kRefused,
                        "ardia: too many commands are waiting for replies; "
                        "closing the connection");
    wedged_ = true;
    return false;
  }
  CountCommand(*method);
  if (std::optional<std::string_view> refusal =
          Refusal(*method, session, command.FindDict("params"))) {
    ++RefusedTotal();
    *reply = ErrorReply(*id, session, kRefused, Refused(*method, *refusal));
    return false;
  }
  if (IsPageSignalMethod(*method)) {
    return StartPageSignal(*id, session, *method, command.FindDict("params"),
                           reply);
  }
  outstanding_[key] = NeedsResponse(*method) ? *method : std::string();
  message = base::WriteJson(command).value_or(std::string());
  if (message.empty()) {
    outstanding_.erase(key);
    return false;
  }
  if (*method == "Tracing.start") {
    if (!tracing_active()) {
      trace_start_epoch_ = PrivateProfileEpoch();
    }
    ++tracing_starts_pending_;
  }
  return true;
}

bool TokenClient::StartPageSignal(int id,
                                  const std::string& session,
                                  const std::string& method,
                                  const base::DictValue* params,
                                  std::string* reply) {
  auto bound = targets_.find(session);
  content::DevToolsAgentHost* target =
      session.empty() || bound == targets_.end()
          ? nullptr
          : content::ArdiaDevToolsAgentHostForId(bound->second);
  const std::string type = target ? target->GetType() : std::string();
  content::WebContents* contents = target ? target->GetWebContents() : nullptr;
  if (!contents || (type != content::DevToolsAgentHost::kTypePage &&
                    type != content::DevToolsAgentHost::kTypeTab)) {
    *reply = ErrorReply(id, session, kInvalidParams,
                        "ardia: send this on a session attached to a tab");
    return false;
  }
  const base::DictValue empty;
  const std::pair<std::string, int> key(session, id);
  outstanding_[key] = std::string();
#if BUILDFLAG(IS_MAC)
  if (method == "Ardia.setLeanMode") {
    auto outcome = RunSetLeanMode(params ? *params : empty, contents);
    if (!outcome.has_value()) {
      PageSignalAnswered(id, session,
                         base::unexpected(std::move(outcome.error())));
      return false;
    }
    if (outcome->enabled) {
      lean_leases_[session] = std::move(outcome->lease);
    } else {
      lean_leases_.erase(session);
    }
    base::DictValue out;
    out.Set("enabled", IsLeanModeEnabled(contents));
    PageSignalAnswered(id, session, std::move(out));
    return false;
  }
#endif
  base::ScopedClosureRunner cancel = RunPageSignal(
      method, params ? *params : empty, contents,
      base::BindOnce(&TokenClient::PageSignalAnswered,
                     weak_factory_.GetWeakPtr(), id, session));
  if (outstanding_.contains(key)) {
    running_[key] = std::move(cancel);
  }
  return false;
}

void TokenClient::PageSignalAnswered(
    int id,
    const std::string& session,
    base::expected<base::DictValue, std::string> outcome) {
  if (auto running = running_.find({session, id}); running != running_.end()) {
    std::ignore = running->second.Release();
    running_.erase(running);
  }
  if (!outstanding_.contains({session, id}) || !host_) {
    return;
  }
  std::string message;
  if (outcome.has_value()) {
    base::DictValue answer;
    answer.Set("id", id);
    if (!session.empty()) {
      answer.Set("sessionId", session);
    }
    answer.Set("result", std::move(outcome.value()));
    message = base::WriteJson(answer).value_or(std::string());
  }
  if (message.empty()) {
    message = ErrorReply(id, session, kRefused,
                         outcome.has_value() ? "ardia: the answer isn't JSON"
                                             : outcome.error());
  }
  client_->DispatchProtocolMessage(host_.get(), base::as_byte_span(message));
}

bool TokenClient::ShouldClose() const {
  return wedged_ || closed_;
}

bool TokenClient::MayAttachToURL(const GURL& url, bool is_webui) {
  if (is_webui || TokenRefusedUrl(url)) {
    ++RefusedTotal();
    return false;
  }
  return true;
}

bool TokenClient::MayAttachToRenderFrameHost(content::RenderFrameHost* frame) {
  if (TokenFrameRefused(frame)) {
    ++RefusedTotal();
    return false;
  }
  return true;
}

}

bool TokenRefusedUrl(const GURL& url) {
  return url.SchemeIs("chrome") || url.SchemeIs("chrome-untrusted") ||
         url.SchemeIs("devtools") || url.SchemeIs("chrome-search") ||
         url.SchemeIs("ardia");
}

bool TokenFrameRefused(content::RenderFrameHost* frame) {
  using cli_token_policy_internal::OffTheRecord;
  if (!frame || OffTheRecord(frame->GetBrowserContext()) ||
      frame->GetWebUI() || TokenRefusedUrl(frame->GetLastCommittedURL())) {
    return true;
  }
  Profile* profile = Profile::FromBrowserContext(frame->GetBrowserContext());
  return profile && !IsInspectionAllowed(profile, frame);
}

bool TokenContentsRefused(content::WebContents* contents) {
  using cli_token_policy_internal::OffTheRecord;
  if (!contents || contents->IsBeingDestroyed() ||
      OffTheRecord(contents->GetBrowserContext()) || contents->GetWebUI() ||
      TokenRefusedUrl(contents->GetLastCommittedURL()) ||
      TokenRefusedUrl(contents->GetVisibleURL())) {
    return true;
  }
  Profile* profile = Profile::FromBrowserContext(contents->GetBrowserContext());
  return profile && !IsInspectionAllowed(profile, contents);
}

bool TokenTargetRefused(content::DevToolsAgentHost* host) {
  using cli_token_policy_internal::OffTheRecord;
  if (!host) {
    return true;
  }
  if (host->GetType() == content::DevToolsAgentHost::kTypeBrowser) {
    return false;
  }
  if (content::WebContents* contents = host->GetWebContents()) {
    return TokenContentsRefused(contents);
  }
  return OffTheRecord(host->GetBrowserContext()) ||
         TokenRefusedUrl(host->GetURL());
}

bool TokenClientMayAttach(content::DevToolsAgentHostClient* root_client,
                          content::DevToolsAgentHost* host) {
  if (!IsTokenClient(root_client) || !TokenTargetRefused(host)) {
    return true;
  }
  ++cli_token_policy_internal::RefusedTotal();
  return false;
}

std::unique_ptr<ArdiaDevToolsTokenClient> CreateTokenClient(
    content::DevToolsAgentHostClient* client,
    content::DevToolsAgentHost* host,
    std::string grant,
    base::RepeatingCallback<bool()> still_live,
    base::RepeatingClosure close) {
  return std::make_unique<cli_token_policy_internal::TokenClient>(
      client, host, std::move(grant), std::move(still_live), std::move(close));
}

bool IsTokenClient(content::DevToolsAgentHostClient* root_client) {
  return cli_token_policy_internal::Registry().contains(root_client);
}

int CloseTokenClientsOf(std::string_view grant) {
  if (grant.empty()) {
    return 0;
  }
  std::vector<cli_token_policy_internal::TokenClient*> closing;
  for (const auto& [client, token_client] :
       cli_token_policy_internal::Registry()) {
    if (token_client->grant() == grant && !token_client->closed()) {
      closing.push_back(token_client);
    }
  }
  for (cli_token_policy_internal::TokenClient* token_client : closing) {
    token_client->Close();
  }
  return static_cast<int>(closing.size());
}

base::DictValue TokenCommandTotals() {
  using cli_token_policy_internal::ClampedCount;
  using cli_token_policy_internal::CommandTotals;
  using cli_token_policy_internal::kCountedDomains;
  using cli_token_policy_internal::kOtherDomain;
  base::DictValue totals;
  for (size_t i = 0; i < kCountedDomains.size(); ++i) {
    totals.Set(kCountedDomains[i].field, ClampedCount(CommandTotals()[i]));
  }
  totals.Set("other", ClampedCount(CommandTotals()[kOtherDomain]));
  totals.Set("refused",
             ClampedCount(cli_token_policy_internal::RefusedTotal()));
  totals.Set("closed", ClampedCount(cli_token_policy_internal::ClosedTotal()));
  return totals;
}

}
