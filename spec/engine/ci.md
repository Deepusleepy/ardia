# Engine CI

A change to what an engine is built from builds that engine incrementally on Blacksmith in minutes instead of a
2.5–5 hour local build. PR builds produce an engine that vouched contributors and maintainers can download. On `main`,
the same jobs publish the prebuilt engine, so neither releases nor updates wait on one person's Mac.

| Platform | Runner | Where the built tree lives between runs |
|---|---|---|
| Linux x64 | `blacksmith-32vcpu-ubuntu-2404` | Blacksmith sticky disk `engine-tree-linux-x64-<generation>` at `/home/runner/cb` |
| Windows x64 (cross-built) | `blacksmith-32vcpu-ubuntu-2404` | sticky disk `engine-tree-win-x64-<generation>` |
| macOS arm64 | `blacksmith-12vcpu-macos-27` | Actions artifacts `engine-mac-<generation>-<xcode build>-<sdk>-*` (macOS runners have no sticky disks, and their Actions cache is GitHub's own 10 GB one, too small for a Mac tree) |
| Windows arm64 | `blacksmith-12vcpu-macos-27` (an arm64 host builds V8's arm64 snapshot natively) | Actions artifacts `engine-win-arm64-<generation>-<xcode build>-<sdk>-*` |

Each platform's **generation** is the Chromium version plus a digest of everything its seed reads that a build doesn't
sync again (`scripts/engine/ci/plan.py --generation-only --only <platform>`): both `helium-pins.ini` files, step 1, step
3 with the resources it copies, and on Windows its own step 1, toolchain, step 3 and resource list. A change to any of
them starts a new, cold tree for the platforms it touches: a pull request leaves those platforms out with a notice
(build them locally), and main fails on them with "reseed it" until **Engine seed** has run for each. An unused
sticky disk is evicted after 7 days. Mac artifacts expire by themselves: base parts after 90 days, the rest after 30.
A generation that outlives its base needs a reseed.

## How a build stays incremental

siso decides what to rebuild from file mtimes. Everything here exists to change an mtime only when bytes change:

- **The tree.** On Linux and Windows, the sticky disk is the same ext4 image every run: same path, same mtimes, same
  siso state. On the Mac, `mac_tree.sh` saves the tree as nanosecond-mtime pax tars:
  - a base, split into up to six 3 GiB artifacts;
  - an overlay of what differs from the base;
  - `out/`;
  - a listing of every entry.

  Restore downloads the parts and checks every SHA-256 before extracting. It rebuilds the tree into an empty root,
  removes what was deleted since the base, and fails unless the result is exactly the saved listing.
  - The index naming the parts carries an HMAC keyed by the main-only secret. Main and the seed refuse an index they
    didn't sign, whether or not the cache backend scopes entries by branch.
  - Each part's key is looked up before its index is saved.
  - Seed checkpoints use their own `-seed-index-` prefix, so main never builds on an unfinished seed. `mtime_rescue.py` then
  reconciles siso's recorded state with the image's Xcode: where the content matches the recorded digest, it puts the
  recorded mtime back, or patches the record for a file it can't write.
- **The series.**
  - `sync_tree.py` (macOS and Linux) materializes the whole series from the series base in a scratch dir. It writes into
    the tree only paths whose type, mode, link target or bytes differ, then runs `series.py check`.
  - It reads the series with `series_inventory.py`, which loads `series.py` as a module. A `series.py files --json`
    would have moved every platform's engine key, because `series.py` is a key input.
  - `sync_tree_win.py` runs `series_win.py rewind` and `04-series.sh`, then puts the old mtime back on every file that
    came out byte for byte the same.
- **The build.**
  - `tree.sh build` runs `gn gen` every time: unchanged inputs leave every command line alone.
  - It then runs the builders' own step scripts under the chromium lock.
  - It stops siso with SIGINT at its budget, never a kill.

## A branch keeps its own work

A pull request (or a maintainer's dispatch of Engine CI from any branch other than `main`) builds on main's sealed tree
mounted read-only, and keeps what it built as an overlay of its own (`overlay.py`): every entry that differs from main's
seal manifest, as a nanosecond-mtime pax tar, saved to the Actions cache as
`engine-overlay-<pr-n|ref-branch>-<platform>-<generation>-<run>` on every outcome but a hard kill, a failed build
included. Its next run applies the overlay only when it's the same branch's and main's tree still carries the seal it was
saved on, so a fix to a failed build rebuilds only what the fix changed and what never finished. A branch never applies
another branch's overlay, and after main moves the branch starts again from main's newer tree. The full design is #5081.

## Who can build, store and download

- **PR builds.** Only pull requests into `main` build. A PR's engine builds when its author is on `TEAM.td`, is a
  write collaborator, or is vouched, checked denounced-first. Otherwise a maintainer comments `/engine`. That sets the `engine-ci/approved` status on that exact
  head commit, and the next push needs a new one. The gate lives in `.github/vouch/engine.cjs`, not
  `GATED_WORKFLOWS`: it runs for every PR, not only forks, and it is stricter.
- **PR jobs never write anything main uses.**
  - Their sticky-disk mount has `commit: "false"`, and Blacksmith's sticky-disk branch protection discards any
    non-main clone anyway.
  - Their Actions cache scope is the PR's own.
  - They hold no secrets.
  - Their engine is encrypted to `.github/engine-ci/age-recipient.txt` before it becomes a one-day Actions artifact,
    which anyone signed in can download.
- **Engine store** (`engine-store.yml`, `workflow_run`) is the trusted half. It runs main's code and identifies the PR
  by head repository id, head sha and base branch. It re-decides the policy, takes the artifact of this exact run
  attempt, checks the zip directory before parsing it, decrypts, and checks each size and SHA-256.
  - It uploads to the private `ardia-browser/engines` repo as assets of the `pr-<n>` prerelease, under names that are
    never replaced. A retried store reuses what's already there.
  - While the PR still has that head, it adds an immutable `manifest-<platform>-<run>-<attempt>.json`. The downloader
    takes the newest one, so nothing is ever overwritten in place.
  - It writes with a GitHub App installation token limited to that one repo's contents. The App's key is only in the
    `engine-store` and `engine-access` environments, deployable from `main` only.
- **Download.** The private repo is the gate. **Engine access** syncs its read-only outside collaborators every day and
  on every change to `TEAM.td` or `VOUCHED.td`: team, vouched and write collaborators of this repo get read access.
  Denounced people are removed and their invitations withdrawn. Write grants are cut to read.
  - Revocations run first, each on its own, so one failure doesn't stop the rest.
  - `ENGINES_MAX_OUTSIDE_COLLABORATORS` caps only new invitations. Pending invitations count as seats.
  - If this repo's collaborators can't be listed, the run still revokes and adds from the lists and keeps everyone
    else's current access.
  - **Organization members** read every private repo through the organization's base permission. They are the team,
    and this sync can't take access from them: removing one from the organization is the only way.
- **Known limit: the cache backend's scoping.** `actions/cache` extracts an entry before any step can check it. The
  signed index stops main from building on a tree it didn't save. It can't stop a PR-saved entry from being unpacked
  into a main job if the backend ignored branch scope, which is why setup step 9 asks Blacksmith to confirm it.
- **Known limit.** A pull request's own workflow file runs, so an approved fork can always build and publish its own
  binary somewhere else. What this design guarantees is narrower: nothing from a pull request reaches the official
  store, main's trees or main's caches unless trusted code on `main` decides so. GitHub's "require approval for all
  external contributors" keeps unapproved forks from running at all.
- **The main tree.** Main mounts the sticky disk with commit on only when it will build. The **tripwire**
  (`tripwire.py`) keeps an HMAC over every byte of the tree, keyed by a secret only `engine-publish` holds, and binds
  it to the platform and generation.
  - A main build verifies it first. It refuses a disk anything else committed, a disk with files but no seal, and a
    seal for another platform or generation.
  - It seals again only after a build that ran to completion, whether it built or failed.
  - An interrupted main build leaves the old seal, so the next run refuses until the tree is reseeded.

## Release-eligible engines

Releases never build an engine: they fetch the prebuilt the engine table pins for their key. Only main publishes one
(Engine CI's `main-tree` and `main-mac` in the `engine-publish` environment, or `scripts/publish-engine.sh` from
`origin/main`), and only main adds table rows. Pull request engines live in the private `ardia-browser/engines` repo
as `ci-pr-<n>-<run>` and never reach the tables. The release's "The engine is release-eligible" step
(`scripts/engine/ci/release-eligible.sh`) refuses an adopted engine, a `ci-*` version, and an engine whose recorded
release isn't its table row. The full design, including the weekly clean-rebuild comparison, is #5081.

## Contributors

```
gh auth login                                        # once; accept the invitation to ardia-browser/engines
scripts/engine/fetch-ci-engine.sh --pr 1234          # this machine's platform, into ~/.cache/ardia/ci-engines
scripts/engine/fetch-ci-engine.sh --pr 1234 --install   # macOS, with the PR checked out: the next app build uses it
```

No token goes anywhere but GitHub. `--install` calls `packages/ardiacore/scripts/fetch-engine.sh --adopt`, which
records the engine as `match=exact` with `version=ci-pr-<n>-<run>` under this checkout's macOS engine key.

## Maintainers

- `/engine` on a pull request approves its current head and re-runs its Engine CI run.
- **Engine seed** (dispatch from `main`, one platform at a time) builds a fresh tree in chained jobs that resume each
  other: up to 3 on Linux and Windows, which resume from the disk, and up to 4 on the Mac, which resume from the saved
  cache parts. Run it after a Chromium or Helium move or a change to another seed input, a tripwire failure (with `fresh` for Linux and Windows) or an
  interrupted main build.
- **Main publishes.** For macOS and Linux, main publishes to the `engine-<key12>` prerelease as `scripts/publish-engine.sh`
  and `scripts/linux/publish-engine.sh` do, and the `tables` job opens one pull request, with its issue, that adds the
  rows to `prebuilt-engines*.tsv`. Windows x64 (`main-tree`) and arm64 (`main-mac`, on a Mac runner) both go to
  `windows-engine-<key12>`, and once that release holds both finished engines, `tables` rewrites
  `scripts/windows/engine/prebuilt.json` to pin them (`windows_pin.py`).
  - That PR is opened with `GITHUB_TOKEN`, so its checks don't start by themselves: close and reopen it, or push to it.
  - Main's builds and publishing run on their own when the repository variable `ENGINE_MAIN_PUBLISH` is `true`, without
    waiting for the private engines repo, the App or the age key (which only PR engines need). `ENGINE_CI_ENABLED` turns
    them on too, so stopping main's automatic builds means neither variable is `true`; a dispatch by hand still runs.
    Only `main-tree`, `main-mac` and `tables` hold `contents: write`, each in the main-only `engine-publish`
    environment, and `publish.sh` refuses any ref but main and any HEAD not on `origin/main`.
  - A rerun never replaces a published asset: when the key's release already holds its archive, `publish.sh` uploads
    nothing and takes the table row from that asset's digest, after checking every companion file is there (and on the
    Mac that the symbols name this build's crashes). A release it can't read stops the publish instead of re-uploading,
    and an incomplete one stops with what to upload by hand.

## One-time setup

In order. The PR that added this lists the same steps. Until step 13, only Engine CI's own unit tests run on their own:
pull request builds, the store, `/engine` and the scheduled access sync wait for the repository variable `ENGINE_CI_ENABLED`,
and main's own builds and publishing run when either `ENGINE_CI_ENABLED` or `ENGINE_MAIN_PUBLISH` is `true`.

1. **Create the private repo.** Create `ardia-browser/engines` as a private repo with one commit (a README; a release
   needs a commit to tag), with Issues, Wiki, Projects and Actions off.
2. **Check seats.** Every outside collaborator on a private repo uses a paid Team seat: the vouched people who aren't
   organization members, about 22 today, at $4 each a month. Buy the seats. You can also set the repository variable
   `ENGINES_MAX_OUTSIDE_COLLABORATORS` to cap the sync.
3. **Create the GitHub App.** Create an organization-owned App, `ardia-engine-ci`, with no webhook.
   - Repository permissions: Contents read and write, Administration read and write, Metadata read.
   - Organization permissions: Members read.
   - Install it on `ardia-browser` for the `engines` repo only.
4. **Set up this repo's environments.** In this repo's Settings › Environments, create `engine-publish`, `engine-store`
   and `engine-access`. Under "Deployment branches and tags", set each to Selected branches: `main`.
5. **Add the App's ID and key.**
   - Add the repository variable `ENGINE_CI_APP_ID`, set to the App's ID.
   - Add the App's private key as the secret `ENGINE_CI_APP_KEY` in `engine-store` and `engine-access`.
6. **Add the tripwire key.** Generate it with `openssl rand -hex 32` and add it as `ENGINE_TRIPWIRE_KEY` in
   `engine-publish`.
7. **Set up the age key.**
   - Run `age-keygen -o engine-ci.age`.
   - Add the `AGE-SECRET-KEY-…` line as `ENGINE_AGE_IDENTITY` in `engine-store`.
   - Commit the `age1…` public line to `.github/engine-ci/age-recipient.txt` on `main`. PR builds fail with a clear
     message until it's there.
8. **Turn on sticky-disk branch protection.** In the Blacksmith dashboard, open the Settings page and turn on
   **Branch Protection** for sticky disks. Blacksmith's docs say only "the settings page of your Blacksmith dashboard"
   and don't name the exact toggle. With it on, only default-branch `push`, `schedule` and `workflow_dispatch` jobs
   commit a disk.
9. **Raise Blacksmith's cache limit and confirm its scoping.** Blacksmith runners keep `actions/cache` entries in
   Blacksmith's own cache, 25 GB per repo today. One Mac tree is about 17 GB, and a week of saves comes to about 40 GB
   with the repo's other caches. GitHub's own cache settings don't apply to Blacksmith runners. Ask Blacksmith support
   (support@blacksmith.sh) for two things:
   - raise ardia-browser/ardia's cache to 80 GB;
   - confirm that their cache keeps GitHub's branch scoping, so an entry a pull request run saves is never restored by
     a run on `main`.
10. **Require approval for outside contributors.** In this repo's Settings › Actions › General › "Approval for running
    fork pull request workflows from contributors", choose "Require approval for all external contributors".
11. **Run Engine access.** Run it with `dry_run`, read its summary, then run it again without.
12. **Seed the trees.** Run **Engine seed** once each for `linux-x64`, `win-x64` and `mac-arm64`.
13. **Switch it on.** Set the repository variable `ENGINE_CI_ENABLED` to `true`. Pull request and main builds, the
    store, `/engine` and the daily access sync start from then on; delete the variable to stop them all again.
14. **Prove it.** Open a pull request that changes one patch, and check its step count and download.

## Cost

| Item | Cost |
|---|---|
| A PR build | about $1–1.6 on Linux or Windows (32 vCPU at $0.064/min) and $4–6.4 on the Mac (12 vCPU at $0.16/min) |
| A main build | about $1.3–2.2 on Linux or Windows, $5.6–7.2 on the Mac |
| Sticky disks | about 110 GB at $0.50/GB-month, about $55 a month |
| Seats | about $88 a month |
| Blacksmith cache above 25 GB | ask Blacksmith; free up to 25 GB |
| A seed | about $12–15 per Linux or Windows tree and $40–48 for the Mac, at every Chromium or Helium move or seed-input change |
