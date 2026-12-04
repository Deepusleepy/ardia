// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_TOKEN_POLICY_INTERNAL_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_TOKEN_POLICY_INTERNAL_H_

#include <cstddef>
#include <cstdint>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <utility>

#include "base/functional/callback.h"
#include "base/functional/callback_helpers.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/scoped_refptr.h"
#include "base/memory/weak_ptr.h"
#include "base/types/expected.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_token_policy.h"

class GURL;

namespace content {
class BrowserContext;
class DevToolsAgentHost;
class DevToolsAgentHostClient;
class RenderFrameHost;
}

namespace ardia {
namespace cli_token_policy_internal {

inline constexpr int kInvalidRequest = -32600;
inline constexpr int kInvalidParams = -32602;
inline constexpr int kParseError = -32700;
inline constexpr int kRefused = -32000;
inline constexpr size_t kMaxPending = 4096;
inline constexpr size_t kMaxWithheld = 4096;

bool NeedsResponse(std::string_view method);
bool TargetIdRefused(const std::string* target_id);
bool AnyPrivateProfile();
uint64_t PrivateProfileEpoch();
uint64_t& RefusedTotal();
uint64_t& ClosedTotal();
bool OffTheRecord(content::BrowserContext* context);
bool IsOffscreenTarget(const std::string* target_id);
void CountCommand(std::string_view method);

std::string ErrorReply(int id,
                       const std::string& session,
                       int code,
                       const std::string& message);

class TokenClient;

std::map<content::DevToolsAgentHostClient*, TokenClient*>& Registry();

class TokenClient : public ArdiaDevToolsTokenClient {
 public:
  TokenClient(content::DevToolsAgentHostClient* client,
              content::DevToolsAgentHost* host,
              std::string grant,
              base::RepeatingCallback<bool()> still_live,
              base::RepeatingClosure close);
  ~TokenClient() override;

  const std::string& grant() const { return grant_; }
  bool closed() const { return closed_; }
  bool tracing_active() const {
    return tracing_confirmed_ || tracing_starts_pending_ > 0;
  }
  void Close();

  bool FilterCommand(std::string& message, std::string* reply) override;
  bool FilterEvent(std::string& message) override;
  bool ShouldClose() const override;
  bool MayAttachToURL(const GURL& url, bool is_webui) override;
  bool MayAttachToRenderFrameHost(content::RenderFrameHost* frame) override;

 private:
  bool CheckLive();
  void ForgetSession(const std::string& session);
  void ForgetSessionTree(const std::string& session);
  void NoteTargetEvent(std::string_view method, const std::string& message);
  bool FilterTargetEvent(std::string_view method, std::string& message);
  bool Withhold(const std::string& session, const std::string& target_id);
  std::optional<std::string_view> Refusal(const std::string& method,
                                          const std::string& session,
                                          const base::DictValue* params) const;
  bool OnBrowserTarget(const std::string& session) const;
  bool FilterResponse(int id, const std::string& method, std::string& message);
  bool StartPageSignal(int id,
                       const std::string& session,
                       const std::string& method,
                       const base::DictValue* params,
                       std::string* reply);
  void PageSignalAnswered(int id,
                          const std::string& session,
                          base::expected<base::DictValue, std::string> outcome);

  const raw_ptr<content::DevToolsAgentHostClient> client_;
  const scoped_refptr<content::DevToolsAgentHost> host_;
  const std::string grant_;
  base::RepeatingCallback<bool()> still_live_;
  base::RepeatingClosure close_;
  std::map<std::string, std::string> targets_;
  std::map<std::string, std::string> parents_;
  std::map<std::pair<std::string, int>, std::string> outstanding_;
  std::map<std::pair<std::string, int>, base::ScopedClosureRunner> running_;
  std::set<std::pair<std::string, std::string>> withheld_;
  bool tracing_confirmed_ = false;
  int tracing_starts_pending_ = 0;
  uint64_t trace_start_epoch_ = 0;
  std::map<std::string, base::ScopedClosureRunner> lean_leases_;
  bool wedged_ = false;
  bool closed_ = false;
  base::WeakPtrFactory<TokenClient> weak_factory_{this};
};

}
}

#endif
