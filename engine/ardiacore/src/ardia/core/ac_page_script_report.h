#ifndef ARDIA_CORE_AC_PAGE_SCRIPT_REPORT_H_
#define ARDIA_CORE_AC_PAGE_SCRIPT_REPORT_H_

#include <stdint.h>

#include <optional>
#include <utility>

namespace ardiacore {

template <typename Document>
class PageScriptReport {
 public:
  void Installed(const Document& document, int32_t script_id) {
    if (script_id > 0) {
      pending_.emplace(document, script_id);
    }
  }

  void Committed(const Document& document) { committed_ = document; }

  bool Ready(const Document& document) {
    if (pending_ && pending_->first != document) {
      pending_.reset();
    }
    return pending_ && committed_ == document;
  }

  int32_t Take() {
    const int32_t script_id = pending_->second;
    pending_.reset();
    reported_ = true;
    return script_id;
  }

  bool Released() {
    pending_.reset();
    return std::exchange(reported_, false);
  }

 private:
  std::optional<std::pair<Document, int32_t>> pending_;
  std::optional<Document> committed_;
  bool reported_ = false;
};

}

#endif
