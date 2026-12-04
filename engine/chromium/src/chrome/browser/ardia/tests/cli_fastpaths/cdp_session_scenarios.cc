#include <cstdlib>
#include <iostream>
#include <string>
#include <string_view>

#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "base/task/sequenced_task_runner.h"
#include "chrome/browser/ardia/ac_cli_cdp.h"
#include "content/public/browser/devtools_agent_host.h"
#include "content/public/browser/web_contents.h"
#include "url/gurl.h"

namespace ardia {

bool CliRefusedUrl(const GURL&) {
  return false;
}

bool CliFrameRefused(content::RenderFrameHost*) {
  return false;
}

}

namespace {

void Check(bool ok, const char* msg) {
  if (!ok) {
    std::cerr << "FAIL: " << msg << "\n";
    std::exit(1);
  }
}

void Feed(ardia::CdpSession* session,
          content::DevToolsAgentHost* host,
          std::string_view payload) {
  session->DispatchProtocolMessage(host, base::as_byte_span(payload));
}

void TestPreSinkEventPreserved() {
  content::WebContents wc;
  content::DevToolsAgentHost host;
  host.contents = &wc;
  content::DevToolsAgentHost::g_instance = &host;

  ardia::CdpAccess access;
  std::string err;
  auto session = ardia::CdpSession::Attach(&wc, access, &err);
  Check(session != nullptr && err.empty(), "pre-sink attach succeeds");

  auto* runner = base::SequencedTaskRunner::GetCurrentDefault();
  runner->Drain();

  Feed(session.get(), &host,
       "{\"method\":\"Target.attachedToTarget\",\"params\":{}}");
  Check(runner->pending_count() == 1,
        "event before SetEventSink or Send is queued for delivery");

  int early_events = 0;
  session->SetEventSink(ardia::CdpEventSink(
      [&](const std::string& method, base::DictValue, const std::string&,
          size_t) {
        if (method == "Target.attachedToTarget") {
          ++early_events;
        }
      }));
  runner->Drain();
  Check(early_events == 1,
        "event arriving before SetEventSink delivers once sink is installed");

  session->SetEventSink(ardia::CdpEventSink());
  Feed(session.get(), &host,
       "{\"method\":\"Network.responseReceived\",\"params\":{}}");
  Check(runner->pending_count() == 0,
        "event after explicit sink clear drops zero-copy");
  Check(session->TakeDroppedEvents() == 0,
        "cleared-sink drop does not increment dropped_events");

  session.reset();
  runner->Drain();
  content::DevToolsAgentHost::g_instance = nullptr;
}

void TestZeroCopyDropsAndDeliveries() {
  content::WebContents wc;
  content::DevToolsAgentHost host;
  host.contents = &wc;
  content::DevToolsAgentHost::g_instance = &host;

  ardia::CdpAccess access;
  access.max_reply_bytes = 64;
  access.max_event_bytes = 64;
  std::string err;
  auto session = ardia::CdpSession::Attach(&wc, access, &err);
  Check(session != nullptr && err.empty(), "attach succeeds");

  auto* runner = base::SequencedTaskRunner::GetCurrentDefault();
  runner->Drain();

  int got_val = 0;
  session->Send("Test.ok", base::DictValue(),
                base::BindOnce([&](ardia::CdpResult r) {
                  Check(r.has_value(), "id 1 reply succeeds");
                  got_val = r->FindInt("val").value_or(0);
                }));
  Feed(session.get(), &host, "{\"id\":1,\"result\":{\"val\":42}}");
  Check(runner->pending_count() == 1, "valid pending reply posts one task");
  runner->Drain();
  Check(got_val == 42, "valid pending reply delivers value");

  Feed(session.get(), &host,
       "{\"method\":\"Network.responseReceived\",\"params\":{\"x\":1}}");
  Check(runner->pending_count() == 0,
        "event after Send without sink posts zero tasks");
  Check(session->TakeDroppedEvents() == 0,
        "event without event_sink does not increment dropped_events");

  Feed(session.get(), &host, "{\"id\":999,\"result\":{\"stale\":true}}");
  Check(runner->pending_count() == 0, "stale reply id posts zero tasks");

  std::string huge_stale = "{\"id\":888,\"result\":{\"pad\":\"" +
                           std::string(200, 'a') + "\"}}";
  Feed(session.get(), &host, huge_stale);
  Check(runner->pending_count() == 0,
        "oversized stale reply id posts zero tasks");

  std::string refused_err;
  session->Send("Test.big", base::DictValue(),
                base::BindOnce([&](ardia::CdpResult r) {
                  Check(!r.has_value(), "oversized pending reply fails");
                  refused_err = r.error();
                }),
                {}, std::nullopt);
  std::string huge_valid = "{\"id\":2 ,\"result\":{\"pad\":\"" +
                           std::string(200, 'b') + "\"}}";
  Feed(session.get(), &host, huge_valid);
  Check(runner->pending_count() == 1,
        "oversized pending reply with whitespace after id posts RefuseReply");
  runner->Drain();
  Check(refused_err.find("over the most a socket line carries") !=
            std::string::npos,
        "RefuseReply returns size error even with whitespace after id");

  bool spaced_ok = false;
  session->Send("Test.spaced", base::DictValue(),
                base::BindOnce([&](ardia::CdpResult r) {
                  Check(r.has_value(), "spaced id reply succeeds");
                  spaced_ok = r->FindBool("ok").value_or(false);
                }),
                {}, std::nullopt);
  Feed(session.get(), &host, "{\"id\": 3,\"result\":{\"ok\":true}}");
  Check(runner->pending_count() == 1, "spaced id reply posts Deliver");
  runner->Drain();
  Check(spaced_ok, "spaced id reply delivers value");

  std::string leading_space_err;
  session->Send("Test.spacedBig", base::DictValue(),
                base::BindOnce([&](ardia::CdpResult r) {
                  Check(!r.has_value(), "oversized spaced id reply fails");
                  leading_space_err = r.error();
                }),
                {}, std::nullopt);
  std::string huge_spaced = "{\"id\": 4 ,\"result\":{\"pad\":\"" +
                            std::string(200, 'c') + "\"}}";
  Feed(session.get(), &host, huge_spaced);
  Check(runner->pending_count() == 1,
        "oversized leading-space id reply posts RefuseReply");
  runner->Drain();
  Check(leading_space_err.find("over the most a socket line carries") !=
            std::string::npos,
        "RefuseReply catches oversized reply with leading space before id");

  int events_seen = 0;
  std::string last_method;
  std::string last_session;
  size_t last_bytes = 0;
  session->SetEventSink(ardia::CdpEventSink(
      [&](const std::string& method, base::DictValue,
          const std::string& session_id, size_t bytes) {
        ++events_seen;
        last_method = method;
        last_session = session_id;
        last_bytes = bytes;
      }));

  Feed(session.get(), &host,
       "{\"method\":\"Page.load\",\"params\":{},\"sessionId\":\"s1\"}");
  Check(runner->pending_count() == 1, "subscribed event posts Deliver");
  runner->Drain();
  Check(events_seen == 1 && last_method == "Page.load" && last_session == "s1",
        "subscribed event delivers method and session");

  std::string huge_event = "{\"method\":\"DOM.huge\",\"params\":{\"p\":\"" +
                           std::string(120, 'z') +
                           "\"},\"sessionId\":\"s2\"}";
  Feed(session.get(), &host, huge_event);
  Check(runner->pending_count() == 1, "oversized event posts DeliverCut");
  runner->Drain();
  Check(events_seen == 2 && last_method == "DOM.huge" && last_session == "s2" &&
            last_bytes == huge_event.size(),
        "oversized event delivers truncated metadata");

  for (int i = 0; i < 4005; ++i) {
    Feed(session.get(), &host, "{\"method\":\"Page.tick\",\"params\":{}}");
  }
  Check(session->TakeDroppedEvents() == 5,
        "event queue caps at 4000 and counts drops");
  runner->Drain();
  Check(events_seen == 4002, "all 4000 queued events deliver on drain");

  session.reset();
  runner->Drain();
  content::DevToolsAgentHost::g_instance = nullptr;
}

}

int main() {
  TestPreSinkEventPreserved();
  TestZeroCopyDropsAndDeliveries();
  std::cout << "cdp session fastpaths passed\n";
  return 0;
}
