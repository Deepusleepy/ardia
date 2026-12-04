#include <cstdio>
#include <cstdlib>
#include <optional>
#include <string>

#include "base/json/json_reader.h"
#include "base/values.h"
#include "chrome/browser/ardia/ac_cli_token_command.h"

#define CHECK(cond)                                                          \
  do {                                                                       \
    if (!(cond)) {                                                           \
      std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__, __LINE__, \
                   #cond);                                                   \
      std::abort();                                                          \
    }                                                                        \
  } while (0)

namespace {

bool ForwardsVerbatim(const std::string& message) {
  std::optional<base::DictValue> command = base::JSONReader::ReadDict(message);
  CHECK(command.has_value());
  return ardia::CommandForwardsVerbatim(message, *command);
}

std::string NestedParams(int levels, char open) {
  std::string params = "{\"a\":";
  for (int i = 1; i < levels; ++i) {
    params += open == '{' ? "{\"a\":" : "[";
  }
  params += "1";
  for (int i = 1; i < levels; ++i) {
    params += open == '{' ? "}" : "]";
  }
  params += "}";
  return R"({"id":40,"method":"Runtime.evaluate","params":)" + params + "}";
}

void TestTokenCommandForwardsVerbatim() {
  CHECK(ForwardsVerbatim(R"({"id":1,"method":"Runtime.evaluate","params":{"expression":"const s = \"a\\\"b{}[]\"; 1+1","returnByValue":true}})"));
  CHECK(ForwardsVerbatim(R"( { "id" : 2 , "method" : "Page.enable" , "sessionId" : "S1" } )"));
  CHECK(ForwardsVerbatim(R"({"id":3,"method":"Target.attachToTarget","params":{"targetId":"T1","flatten":true,"nested":{"targetId":"x","other":"y"}}})"));
  CHECK(ForwardsVerbatim(R"({"id":4,"method":"Runtime.evaluate","params":{}})"));
  CHECK(ForwardsVerbatim(R"({"id":5,"method":"Runtime.evaluate","params":{"expression":"[\"]\",{\"}\":1}]"}})"));

  CHECK(!ForwardsVerbatim(R"({"id":10,"method":"Page.navigate","method":"Runtime.evaluate","params":{"expression":"1"}})"));
  CHECK(!ForwardsVerbatim("{\"id\":11,\"\\u006dethod\":\"Runtime.evaluate\",\"params\":{\"expression\":\"1\"}}"));
  CHECK(!ForwardsVerbatim(R"({"id":12,"method":"Runtime.evaluate","extra":1})"));
  CHECK(!ForwardsVerbatim(R"({"id":13,"method":"Target.attachToTarget","params":{"targetId":"T1","flatten":true,"flatten":false}})"));
  CHECK(!ForwardsVerbatim("{\"id\":14,\"method\":\"Target.attachToTarget\",\"params\":{\"targetId\":\"T1\",\"target\\u0049d\":\"T2\",\"flatten\":true}}"));
  CHECK(!ForwardsVerbatim(R"({"id":14,"method":"Target.attachToTarget","params":{"targetId":"T1","targetId":"T2","flatten":true}})"));
  CHECK(!ForwardsVerbatim(R"({"id":15,"method":"Runtime.evaluate","params":[]})"));
  CHECK(!ForwardsVerbatim(R"({"id":16,"id":16,"method":"Runtime.evaluate"})"));
  CHECK(!ForwardsVerbatim(R"({"id":17,"method":"Target.attachToTarget","params":{"targetId":"T1","nested":{"targetId":"x","targetId":"y"}}})"));
  CHECK(!ForwardsVerbatim(R"({"id":18,"method":"Input.dispatchKeyEvent","params":{"list":[{"k":1},{"k":1,"k":2}]}})"));
  CHECK(!ForwardsVerbatim(R"({"id":19,"method":"Input.dispatchKeyEvent","params":{"list":[[{"a":{"b":1,"b":2}}]]}})"));
  CHECK(!ForwardsVerbatim("{\"id\":20,\"method\":\"Input.dispatchKeyEvent\",\"params\":{\"o\":{\"\\u0061\":1}}}"));
  CHECK(ForwardsVerbatim(R"({"id":21,"method":"Input.dispatchKeyEvent","params":{"list":[{"k":1},{"j":[1,2,{"z":null}]},[],{}],"n":-1.5e3,"b":false}})"));

  base::DictValue parsed;
  parsed.Set("id", 20).Set("method", "Runtime.evaluate");
  CHECK(!ardia::CommandForwardsVerbatim(R"({"id":20,"method":"Runtime.evaluate"} x)", parsed));
  CHECK(!ardia::CommandForwardsVerbatim(R"({"id":20,"method":"Runtime.evaluate")", parsed));
  CHECK(!ardia::CommandForwardsVerbatim(R"({"id":20,"method":"Runtime.evaluate\)", parsed));
  CHECK(!ardia::CommandForwardsVerbatim(R"({"id":20,"method":"Runtime.evaluate","params":{"a":1}})", parsed));
  CHECK(!ardia::CommandForwardsVerbatim("", parsed));

  CHECK(ForwardsVerbatim(NestedParams(63, '{')));
  CHECK(!ForwardsVerbatim(NestedParams(64, '{')));
  CHECK(ForwardsVerbatim(NestedParams(63, '[')));
  CHECK(!ForwardsVerbatim(NestedParams(64, '[')));
  CHECK(!ForwardsVerbatim(NestedParams(150, '{')));

  std::string big = std::string(R"({"id":30,"method":"Runtime.evaluate","params":{"expression":")") + std::string(65536, 'x') + R"("}})";
  CHECK(ForwardsVerbatim(big));
}

}

int main() {
  TestTokenCommandForwardsVerbatim();
  std::printf("token command scenarios passed\n");
  return 0;
}
