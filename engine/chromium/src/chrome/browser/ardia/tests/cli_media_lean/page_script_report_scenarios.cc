#include <cstdio>
#include <cstdlib>
#include <string>

#include "ardia/core/ac_page_script_report.h"

#define CHECK(cond)                                                          \
  do {                                                                       \
    if (!(cond)) {                                                           \
      std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__, __LINE__, \
                   #cond);                                                   \
      std::abort();                                                          \
    }                                                                        \
  } while (0)

namespace {

using Report = ardiacore::PageScriptReport<std::string>;

void AScriptIsReportedOnlyAfterItsDocumentCommits() {
  Report report;
  report.Installed("doc-1", 41);
  CHECK(!report.Ready("doc-1"));
  report.Committed("doc-1");
  CHECK(report.Ready("doc-1"));
  CHECK(report.Take() == 41);
  CHECK(!report.Ready("doc-1"));
}

void ACommitBeforeInstallReportsAtInstall() {
  Report report;
  report.Committed("doc-1");
  CHECK(!report.Ready("doc-1"));
  report.Installed("doc-1", 7);
  CHECK(report.Ready("doc-1"));
  CHECK(report.Take() == 7);
}

void AScriptFromAnotherDocumentIsDropped() {
  Report report;
  report.Installed("old", 5);
  report.Committed("new");
  CHECK(!report.Ready("new"));
  report.Committed("old");
  CHECK(!report.Ready("old"));
}

void AnInvalidScriptIdIsNeverReported() {
  Report report;
  report.Committed("doc-1");
  report.Installed("doc-1", 0);
  CHECK(!report.Ready("doc-1"));
  report.Installed("doc-1", -3);
  CHECK(!report.Ready("doc-1"));
}

void ReleaseClearsOnlyAReportedScriptAndDropsAPendingOne() {
  Report report;
  CHECK(!report.Released());
  report.Committed("doc-1");
  report.Installed("doc-1", 9);
  CHECK(!report.Released());
  CHECK(!report.Ready("doc-1"));
  report.Installed("doc-1", 10);
  CHECK(report.Ready("doc-1"));
  CHECK(report.Take() == 10);
  CHECK(report.Released());
  CHECK(!report.Released());
}

void AWaitWhilePrerenderingKeepsTheScriptForActivation() {
  Report report;
  report.Committed("doc-1");
  report.Installed("doc-1", 12);
  CHECK(report.Ready("doc-1"));
  CHECK(report.Ready("doc-1"));
  CHECK(report.Take() == 12);
}

}

int main() {
  AScriptIsReportedOnlyAfterItsDocumentCommits();
  ACommitBeforeInstallReportsAtInstall();
  AScriptFromAnotherDocumentIsDropped();
  AnInvalidScriptIdIsNeverReported();
  ReleaseClearsOnlyAReportedScriptAndDropsAPendingOne();
  AWaitWhilePrerenderingKeepsTheScriptForActivation();
  std::printf("page script report scenarios passed\n");
  return 0;
}
