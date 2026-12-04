// Copyright 2026 Ardia. Apache-2.0.

#ifndef CHROME_BROWSER_ARDIA_AC_CLI_HIT_PROBE_INTERNAL_H_
#define CHROME_BROWSER_ARDIA_AC_CLI_HIT_PROBE_INTERNAL_H_

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "base/values.h"

namespace content {
class RenderFrameHost;
class WebContents;
}

namespace ardia {
namespace cli_hit_probe_internal {

inline constexpr char kWorld[] = "ardia-signals";
inline constexpr char kGroup[] = "ardia-signals";
inline constexpr char kInside[] =
    "function(n){if((this.nodeType===9?this:this.ownerDocument)!==document)"
    "return \"other-frame\";"
    "for(let i=0;n&&i<4096;i++){if(n===this)return true;"
    "n=n.assignedSlot||n.parentNode||(n instanceof "
    "ShadowRoot?n.host:null)}return false}";
inline constexpr char kPath[] =
    "function(){const a=[];let n=this;for(let i=0;n&&a.length<32&&i<4096;i++)"
    "{if(n.nodeType===1)a.push(n);"
    "n=n.assignedSlot||n.parentNode||(n instanceof "
    "ShadowRoot?n.host:null)}return a}";

struct HitProbeCounts {
  uint64_t hit_tests = 0;
  uint64_t hit_tests_failed = 0;
  uint64_t occluded = 0;
  uint64_t cancelled = 0;
  uint64_t remote_frames = 0;
  int in_flight = 0;
};

HitProbeCounts& ProbeCounts();

bool IsClickType(const std::string& type);

std::string Clipped(const std::string& text, size_t bytes);

bool IsDocumentElement(const std::string& name);

bool FrameInspectable(content::RenderFrameHost* frame);

bool ReachableFramesInspectable(content::WebContents* contents);

content::RenderFrameHost* FrameWithId(content::WebContents* contents,
                                      const std::string& frame_id);

const std::string* ObjectId(const base::DictValue& result);

std::pair<double, double> ScrollOf(const base::DictValue& metrics);

struct ProbeReply {
  int id = 0;
  std::optional<std::string> error;
  base::DictValue result;
};

std::optional<ProbeReply> ParseProbeReply(std::string_view message);

std::vector<std::string> AncestorObjects(const base::DictValue& properties,
                                         size_t limit);

struct AncestorInfo {
  int backend = 0;
  std::string name;
  std::string main_object;
  base::ListValue click_types;
  std::string error;
  bool finalized = false;
};

enum class PrefixOutcome { kPending, kFinished, kFailed };

inline void SetHitNodeName(base::DictValue& out, const std::string& name) {
  if (base::DictValue* hit = out.FindDict("hit")) {
    hit->Set("nodeName", name);
  }
  if (base::DictValue* blocked = out.FindDict("blockedBy")) {
    blocked->Set("nodeName", name);
  }
}

inline void MarkHitOccluded(base::DictValue& out,
                            bool occluded,
                            bool target_found) {
  out.Set("occluded", occluded);
  if (!target_found) {
    out.Set("targetInOtherFrame", true);
  }
  if (occluded) {
    ++ProbeCounts().occluded;
    if (const base::DictValue* hit = out.FindDict("hit")) {
      out.Set("blockedBy", hit->Clone());
    }
  }
}

inline void CollectClickTypes(const base::DictValue& result,
                              base::ListValue& into) {
  const base::ListValue* listeners = result.FindList("listeners");
  if (!listeners) {
    return;
  }
  for (const base::Value& listener : *listeners) {
    const base::DictValue* dict = listener.GetIfDict();
    const std::string* type = dict ? dict->FindString("type") : nullptr;
    if (type && IsClickType(*type) && !into.contains(*type)) {
      into.Append(*type);
    }
  }
}

inline PrefixOutcome AdvanceAncestorPrefix(std::vector<AncestorInfo>& info,
                                           size_t& prefix_checked,
                                           size_t& depth,
                                           base::DictValue& out,
                                           std::string& error_out) {
  while (prefix_checked < info.size() && info[prefix_checked].finalized) {
    const size_t i = prefix_checked++;
    depth = i;
    if (!info[i].error.empty()) {
      error_out = info[i].error;
      return PrefixOutcome::kFailed;
    }
    if (info[i].click_types.empty()) {
      continue;
    }
    base::DictValue holder =
        base::DictValue()
            .Set("backendNodeId", info[i].backend)
            .Set("nodeName", info[i].name)
            .Set("depth", static_cast<int>(i))
            .Set("types", std::move(info[i].click_types));
    if (!IsDocumentElement(info[i].name)) {
      out.Set("hasClickListener", true);
      out.Set("listener", std::move(holder));
      return PrefixOutcome::kFinished;
    }
    if (!out.Find("delegatedTo")) {
      out.Set("delegatedTo", std::move(holder));
    }
  }
  if (prefix_checked == info.size()) {
    depth = info.size();
    return PrefixOutcome::kFinished;
  }
  return PrefixOutcome::kPending;
}

inline bool HitCoordinateValid(double doc_x, double doc_y, double max_coord) {
  return std::isfinite(doc_x) && std::isfinite(doc_y) &&
         std::abs(doc_x) <= max_coord && std::abs(doc_y) <= max_coord;
}

inline void MarkRemoteFrame(base::DictValue& out,
                            const std::string& owned,
                            bool matches_target) {
  ++ProbeCounts().remote_frames;
  out.Set("remoteFrame", base::DictValue().Set("frameId", owned));
  out.Set("unsupported", "remote-frame");
  if (matches_target) {
    out.Set("occluded", false);
  }
}

inline base::DictValue CdpCommandEnvelope(int id,
                                          const std::string& method,
                                          base::DictValue params) {
  return base::DictValue()
      .Set("id", id)
      .Set("method", method)
      .Set("params", std::move(params));
}

inline base::DictValue LocationParams(int x, int y) {
  return base::DictValue()
      .Set("x", x)
      .Set("y", y)
      .Set("includeUserAgentShadowDOM", false)
      .Set("ignorePointerEventsNone", false);
}

inline base::DictValue WorldParams(const std::string& frame_id) {
  return base::DictValue()
      .Set("frameId", frame_id)
      .Set("worldName", kWorld)
      .Set("grantUniveralAccess", false);
}

inline base::DictValue ResolveBackendParams(int backend_id, int world) {
  base::DictValue params;
  params.Set("backendNodeId", backend_id);
  if (world > 0) {
    params.Set("executionContextId", world);
  }
  params.Set("objectGroup", kGroup);
  return params;
}

inline base::DictValue ResolveNodeParams(int node_id, int world) {
  base::DictValue params;
  params.Set("nodeId", node_id);
  if (world > 0) {
    params.Set("executionContextId", world);
  }
  params.Set("objectGroup", kGroup);
  return params;
}

inline base::DictValue InsideCallParams(const std::string& target_obj,
                                        const std::string& hit_obj) {
  return base::DictValue()
      .Set("objectId", target_obj)
      .Set("functionDeclaration", kInside)
      .Set("arguments",
           base::ListValue().Append(base::DictValue().Set("objectId", hit_obj)))
      .Set("returnByValue", true)
      .Set("silent", true);
}

inline base::DictValue PathCallParams(const std::string& hit_obj) {
  return base::DictValue()
      .Set("objectId", hit_obj)
      .Set("functionDeclaration", kPath)
      .Set("returnByValue", false)
      .Set("objectGroup", kGroup)
      .Set("silent", true);
}

inline void FinalizeHitProbeDict(base::DictValue& out,
                                 size_t depth,
                                 size_t ancestor_count) {
  if (!out.Find("hasClickListener")) {
    out.Set("hasClickListener", false);
  }
  out.Set("delegated",
          out.Find("delegatedTo") != nullptr &&
              !out.FindBool("hasClickListener").value_or(false));
  out.Set("ancestorsChecked",
          static_cast<int>(std::min(depth + 1, ancestor_count)));
}

inline std::string FormatProbeStepError(const std::string& method,
                                        const std::string& error) {
  return "ardia: " + method + " failed: " + Clipped(error, 256);
}

inline bool ApplyInsideResult(const base::DictValue& result,
                              base::DictValue& out) {
  const base::DictValue* value = result.FindDict("result");
  if (!value || result.FindDict("exceptionDetails")) {
    return false;
  }
  const std::string* frame = value->FindString("value");
  if (frame && *frame == "other-frame") {
    MarkHitOccluded(out, true, false);
    return true;
  }
  MarkHitOccluded(out, !value->FindBool("value").value_or(false), true);
  return true;
}

inline void ParseAncestorNode(const base::DictValue& result,
                              size_t index,
                              AncestorInfo& slot,
                              base::DictValue& out) {
  const base::DictValue* node = result.FindDict("node");
  std::optional<int> backend =
      node ? node->FindInt("backendNodeId") : std::nullopt;
  const std::string* name = node ? node->FindString("nodeName") : nullptr;
  if (backend && name) {
    slot.backend = *backend;
    slot.name = Clipped(*name, 64);
    if (index == 0) {
      SetHitNodeName(out, slot.name);
    }
  } else {
    slot.finalized = true;
  }
}

}
}

#endif
