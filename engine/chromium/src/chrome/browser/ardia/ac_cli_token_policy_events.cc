// Copyright 2026 Ardia. Apache-2.0.

#include <optional>
#include <string>
#include <vector>
#include <string_view>
#include <utility>

#include "base/json/json_reader.h"
#include "base/json/json_writer.h"
#include "base/no_destructor.h"
#include "base/scoped_multi_source_observation.h"
#include "base/scoped_observation.h"
#include "base/strings/string_number_conversions.h"
#include "base/strings/string_util.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_owned_tabs.h"
#include "chrome/browser/ardia/ac_cli_token_policy.h"
#include "chrome/browser/ardia/ac_cli_token_policy_internal.h"
#include "chrome/browser/browser_process.h"
#include "chrome/browser/profiles/profile.h"
#include "chrome/browser/profiles/profile_manager.h"
#include "chrome/browser/profiles/profile_manager_observer.h"
#include "chrome/browser/profiles/profile_observer.h"

namespace ardia {
namespace cli_token_policy_internal {

namespace {

std::string_view ReplySession(std::string_view view) {
  constexpr std::string_view kKey = R"(,"sessionId":")";
  if (view.size() < kKey.size() + 2 || !view.ends_with("\"}")) {
    return std::string_view();
  }
  const size_t end = view.size() - 2;
  const size_t open = view.rfind('"', end - 1);
  if (open == std::string_view::npos || open + 1 < kKey.size() ||
      view.substr(open + 1 - kKey.size(), kKey.size()) != kKey) {
    return std::string_view();
  }
  return view.substr(open + 1, end - open - 1);
}

std::optional<int> ParseResponseId(std::string_view view) {
  constexpr std::string_view kResponse = R"({"id":)";
  if (!view.starts_with(kResponse)) {
    return std::nullopt;
  }
  size_t end = kResponse.size();
  if (end < view.size() && view[end] == '-') {
    ++end;
  }
  while (end < view.size() && base::IsAsciiDigit(view[end])) {
    ++end;
  }
  int id = 0;
  if (end >= view.size() || (view[end] != ',' && view[end] != '}') ||
      !base::StringToInt(view.substr(kResponse.size(), end - kResponse.size()),
                         &id)) {
    return std::nullopt;
  }
  return id;
}

std::optional<base::DictValue> ParseObject(const std::string& message) {
  std::optional<base::Value> parsed =
      base::JSONReader::Read(message, base::JSON_PARSE_RFC);
  if (!parsed || !parsed->is_dict()) {
    return std::nullopt;
  }
  return std::move(parsed->GetDict());
}

void CloseTracingClients() {
  std::vector<TokenClient*> closing;
  for (const auto& [client, token_client] : Registry()) {
    if (token_client->tracing_active() && !token_client->closed()) {
      closing.push_back(token_client);
    }
  }
  for (TokenClient* token_client : closing) {
    token_client->Close();
  }
}

class PrivateProfileWatcher : public ProfileManagerObserver,
                              public ProfileObserver {
 public:
  static PrivateProfileWatcher& Get() {
    static base::NoDestructor<PrivateProfileWatcher> watcher;
    return *watcher;
  }

  PrivateProfileWatcher() {
    ProfileManager* manager =
        g_browser_process ? g_browser_process->profile_manager() : nullptr;
    if (!manager) {
      return;
    }
    manager_observation_.Observe(manager);
    for (Profile* profile : manager->GetLoadedProfiles()) {
      Watch(profile);
    }
  }

  uint64_t epoch() const { return epoch_; }

  void OnProfileAdded(Profile* profile) override {
    Watch(profile);
    if (profile && profile->IsOffTheRecord()) {
      NotePrivateProfile();
    }
  }

  void OnProfileManagerDestroying() override {
    profile_observations_.RemoveAllObservations();
    manager_observation_.Reset();
  }

  void OnOffTheRecordProfileCreated(Profile* off_the_record) override {
    NotePrivateProfile();
  }

  void OnProfileWillBeDestroyed(Profile* profile) override {
    if (profile_observations_.IsObservingSource(profile)) {
      profile_observations_.RemoveObservation(profile);
    }
  }

 private:
  void Watch(Profile* profile) {
    if (!profile || profile->IsOffTheRecord() ||
        profile_observations_.IsObservingSource(profile)) {
      return;
    }
    profile_observations_.AddObservation(profile);
    if (profile->HasAnyOffTheRecordProfile()) {
      NotePrivateProfile();
    }
  }

  void NotePrivateProfile() {
    ++epoch_;
    CloseTracingClients();
  }

  base::ScopedObservation<ProfileManager, ProfileManagerObserver>
      manager_observation_{this};
  base::ScopedMultiSourceObservation<Profile, ProfileObserver>
      profile_observations_{this};
  uint64_t epoch_ = 0;
};

}

bool AnyPrivateProfile() {
  ProfileManager* profiles =
      g_browser_process ? g_browser_process->profile_manager() : nullptr;
  if (!profiles) {
    return true;
  }
  for (Profile* profile : profiles->GetLoadedProfiles()) {
    if (profile->HasAnyOffTheRecordProfile()) {
      return true;
    }
  }
  return false;
}

uint64_t PrivateProfileEpoch() {
  return PrivateProfileWatcher::Get().epoch();
}

bool TokenClient::FilterEvent(std::string& message) {
  if (!CheckLive()) {
    return false;
  }
  if (tracing_active() &&
      (AnyPrivateProfile() || PrivateProfileEpoch() != trace_start_epoch_)) {
    Close();
    return false;
  }
  std::string_view view(message);
  constexpr std::string_view kEvent = R"({"method":")";
  if (view.starts_with(kEvent)) {
    const size_t end = view.find('"', kEvent.size());
    if (end == std::string_view::npos) {
      return true;
    }
    const std::string method(view.substr(kEvent.size(), end - kEvent.size()));
    if (method == "Target.receivedMessageFromTarget") {
      ++RefusedTotal();
      return false;
    }
    if ((method == "Browser.downloadWillBegin" ||
         method == "Browser.downloadProgress" ||
         method.starts_with("Tracing.")) &&
        AnyPrivateProfile()) {
      ++RefusedTotal();
      return false;
    }
    if (method == "Tracing.tracingComplete") {
      tracing_confirmed_ = false;
    }
    if (!FilterTargetEvent(method, message)) {
      return false;
    }
    if (method == "Target.attachedToTarget" ||
        method == "Target.detachedFromTarget" ||
        method == "Target.targetDestroyed") {
      NoteTargetEvent(method, message);
    }
    return true;
  }
  if (outstanding_.empty()) {
    return true;
  }
  std::optional<int> id = ParseResponseId(view);
  std::string session;
  if (id) {
    session = std::string(ReplySession(view));
  } else {
    std::optional<base::DictValue> parsed = ParseObject(message);
    if (!parsed) {
      return true;
    }
    id = parsed->FindInt("id");
    if (!id) {
      return true;
    }
    if (const std::string* found = parsed->FindString("sessionId")) {
      session = *found;
    }
  }
  auto it = outstanding_.find({session, *id});
  if (it == outstanding_.end()) {
    return true;
  }
  const std::string method = std::move(it->second);
  outstanding_.erase(it);
  if (method.empty()) {
    return true;
  }
  return FilterResponse(*id, method, message);
}

bool TokenClient::Withhold(const std::string& session,
                           const std::string& target_id) {
  auto key = std::make_pair(session, target_id);
  if (withheld_.contains(key)) {
    return true;
  }
  if (withheld_.size() >= kMaxWithheld) {
    wedged_ = true;
    Close();
    return false;
  }
  withheld_.insert(std::move(key));
  return true;
}

bool TokenClient::FilterTargetEvent(std::string_view method,
                                    std::string& message) {
  const bool described = method == "Target.targetCreated" ||
                         method == "Target.targetInfoChanged" ||
                         method == "Target.attachedToTarget";
  const bool ending = method == "Target.targetDestroyed" ||
                      method == "Target.targetCrashed";
  if (!described && !ending) {
    return true;
  }
  std::optional<base::DictValue> event = ParseObject(message);
  base::DictValue* params = event ? event->FindDict("params") : nullptr;
  if (!params) {
    return !described;
  }
  const std::string* event_session = event->FindString("sessionId");
  const std::string session = event_session ? *event_session : std::string();
  if (ending) {
    const std::string* target_id = params->FindString("targetId");
    if (!target_id) {
      return true;
    }
    const auto key = std::make_pair(session, *target_id);
    const bool was_withheld = withheld_.contains(key);
    if (was_withheld && method == "Target.targetDestroyed") {
      withheld_.erase(key);
    }
    return !was_withheld;
  }
  const base::DictValue* info = params->FindDict("targetInfo");
  const std::string* found = info ? info->FindString("targetId") : nullptr;
  if (!found) {
    ++RefusedTotal();
    return false;
  }
  const std::string target_id = *found;
  const bool refused = TargetIdRefused(&target_id);
  const auto key = std::make_pair(session, target_id);
  const bool was_withheld = withheld_.contains(key);
  if (method == "Target.attachedToTarget") {
    if (refused) {
      ++RefusedTotal();
    }
    return !refused;
  }
  if (refused) {
    ++RefusedTotal();
    if (!Withhold(session, target_id)) {
      return false;
    }
    if (method != "Target.targetInfoChanged" || was_withheld) {
      return false;
    }
    base::DictValue gone;
    gone.Set("targetId", target_id);
    base::DictValue rewritten;
    rewritten.Set("method", "Target.targetDestroyed");
    rewritten.Set("params", std::move(gone));
    if (event_session) {
      rewritten.Set("sessionId", *event_session);
    }
    std::optional<std::string> text = base::WriteJson(rewritten);
    if (!text) {
      return false;
    }
    message = std::move(*text);
    return true;
  }
  if (was_withheld) {
    withheld_.erase(key);
    if (method == "Target.targetInfoChanged") {
      event->Set("method", "Target.targetCreated");
      std::optional<std::string> text = base::WriteJson(*event);
      if (!text) {
        return false;
      }
      message = std::move(*text);
    }
  }
  return true;
}

void TokenClient::ForgetSession(const std::string& session) {
  std::erase_if(outstanding_, [&](const auto& entry) {
    if (entry.first.first != session) {
      return false;
    }
    if (entry.second == "Tracing.start" && tracing_starts_pending_ > 0) {
      --tracing_starts_pending_;
    }
    return true;
  });
  std::erase_if(running_, [&](const auto& entry) {
    return entry.first.first == session;
  });
  std::erase_if(withheld_, [&](const auto& entry) {
    return entry.first == session;
  });
  lean_leases_.erase(session);
}

void TokenClient::ForgetSessionTree(const std::string& session) {
  std::vector<std::string> pending = {session};
  while (!pending.empty()) {
    const std::string current = std::move(pending.back());
    pending.pop_back();
    for (const auto& [child, parent] : parents_) {
      if (parent == current) {
        pending.push_back(child);
      }
    }
    targets_.erase(current);
    parents_.erase(current);
    ForgetSession(current);
  }
}

void TokenClient::NoteTargetEvent(std::string_view method,
                                  const std::string& message) {
  std::optional<base::DictValue> event = ParseObject(message);
  if (!event) {
    return;
  }
  const base::DictValue* params = event->FindDict("params");
  const std::string* event_session = event->FindString("sessionId");
  if (!params) {
    return;
  }
  if (method == "Target.targetDestroyed") {
    if (const std::string* target_id = params->FindString("targetId")) {
      ForgetCliOwnedTarget(*target_id);
    }
    return;
  }
  const std::string* child = params->FindString("sessionId");
  if (!child) {
    return;
  }
  if (method == "Target.detachedFromTarget") {
    ForgetSessionTree(*child);
    return;
  }
  const base::DictValue* info = params->FindDict("targetInfo");
  const std::string* target_id = info ? info->FindString("targetId") : nullptr;
  if (target_id) {
    targets_[*child] = *target_id;
    parents_[*child] = event_session ? *event_session : std::string();
  }
}

bool TokenClient::FilterResponse(int id,
                                 const std::string& method,
                                 std::string& message) {
  std::optional<base::DictValue> response = ParseObject(message);
  if (method == "Tracing.start") {
    if (tracing_starts_pending_ > 0) {
      --tracing_starts_pending_;
    }
    if (response && response->FindDict("result") && !response->Find("error")) {
      tracing_confirmed_ = true;
    }
    return true;
  }
  if (!response) {
    return true;
  }
  base::DictValue* result = response->FindDict("result");
  if (!result) {
    return true;
  }
  if (method == "Target.createTarget") {
    if (const std::string* target_id = result->FindString("targetId")) {
      NoteCliOwnedTarget(*target_id);
    }
    return true;
  }
  bool annotated = false;
  if (method == "Target.getTargets") {
    if (base::ListValue* infos = result->FindList("targetInfos")) {
      const size_t listed = infos->size();
      infos->EraseIf([&](const base::Value& info) {
        const std::string* target_id =
            info.is_dict() ? info.GetDict().FindString("targetId") : nullptr;
        return TargetIdRefused(target_id);
      });
      if (infos->size() != listed) {
        RefusedTotal() += listed - infos->size();
        annotated = true;
      }
      for (base::Value& info : *infos) {
        if (IsOffscreenTarget(info.GetDict().FindString("targetId"))) {
          info.GetDict().Set("ardiaOffscreen", true);
          annotated = true;
        }
      }
    }
  } else if (method == "Target.getTargetInfo") {
    base::DictValue* info = result->FindDict("targetInfo");
    const std::string* target_id = info ? info->FindString("targetId") : nullptr;
    if (TargetIdRefused(target_id)) {
      ++RefusedTotal();
      const std::string* session = response->FindString("sessionId");
      message = ErrorReply(id, session ? *session : std::string(), kRefused,
                           "ardia: Target.getTargetInfo on that target isn't "
                           "allowed for the ardia command");
      return true;
    }
    if (IsOffscreenTarget(target_id)) {
      info->Set("ardiaOffscreen", true);
      annotated = true;
    }
  }
  if (annotated) {
    std::optional<std::string> rewritten = base::WriteJson(*response);
    if (rewritten) {
      message = std::move(*rewritten);
    }
  }
  return true;
}

}
}
