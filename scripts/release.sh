#!/usr/bin/env bash
set -euo pipefail

usage="usage: scripts/release.sh <version> [--rc] [--phased <seconds>] [--phase build|sign|check]  (a -nightly.<n> version is a nightly; it builds the GPUI app in GPUI_TREE, this checkout by default, nightly only)"
version="${1:?$usage}"
shift
rc=0
phased=""
phase=all
while [ $# -gt 0 ]; do
  case "$1" in
    --rc) rc=1 ;;
    --phase)
      phase="${2:-}"
      shift
      case "$phase" in build | sign | check) ;; *) echo "error: --phase is build, sign or check, got '$phase'" >&2; exit 1 ;; esac
      ;;
    --phased)
      phased="${2:-}"
      shift
      case "$phased" in '' | *[!0-9]* | 0) echo "error: --phased takes whole seconds (86400 is a day), got '$phased'" >&2; exit 1 ;; esac
      ;;
    *) echo "error: unknown option $1 ($usage)" >&2; exit 1 ;;
  esac
  shift
done
[ "$rc" = 1 ] && [ -n "$phased" ] && { echo "error: a candidate is never published, so --phased doesn't apply to --rc" >&2; exit 1; }
stages="$(cd "$(dirname "$0")/release" && pwd -P)"
. "$stages/lib.sh"
. "$stages/engine-checks.sh"
. "$root/scripts/lib/paths.sh"
channel="$(channel_of "$version")"

if [ "$rc" = 1 ]; then dist="$root/dist/$version-rc"; else dist="$root/dist/$version"; fi
[ "$rc" = 1 ] && [ -n "${RC_DIST:-}" ] && dist="$(cd "$root" && mkdir -p "$RC_DIST" && cd "$RC_DIST" && pwd)"
app="$dist/export/Ardia.app"
build_input="${RELEASE_BUILD_INPUT:-}"
archive="$dist/Ardia.xcarchive"
[ "$phase" = sign ] && [ -n "$build_input" ] && archive="$build_input/Ardia.xcarchive"
if [ "$phase" = sign ] || [ "$phase" = check ]; then
  built_app="$archive/Products/Applications/Ardia.app"
  [ "$phase" = check ] && built_app="$app"
  archived_kind="$(plutil -extract ArdiaMacApp raw "$built_app/Contents/Info.plist" 2>/dev/null || echo "no GPUI")"
  [ "$archived_kind" = gpui ] || die "the build at $built_app isn't the GPUI app (ArdiaMacApp is $archived_kind)"
fi
[ "$channel" = nightly ] || { echo "error: the GPUI app ships as a nightly only until a GPUI perf gate exists and the owner moves stable to it" >&2; exit 1; }

if [ "$phase" = check ]; then
  [ -d "$app" ] || die "no $app: run --phase sign first"
  "$stages/launch-check.sh" "$app"
  echo "Launch check passed: $app"
  exit 0
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/ac-release-work.XXXXXX")"
trap 'rm -rf "$work"' EXIT
base_feed="$work/appcast.xml"
preflight_mode=release
[ "$rc" = 1 ] && preflight_mode="${RELEASE_PREFLIGHT_MODE:-candidate}"
preflight_args=(--mode "$preflight_mode" --feed "${APPCAST_BASE:-$LATEST_DOWNLOAD_URL/appcast.xml}" --feed-out "$base_feed" --values-out "$work/values")
[ "${RELEASE_FEED_MAY_BE_MISSING:-0}" = 1 ] && preflight_args+=(--allow-no-feed)
node "$stages/preflight.mjs" "$version" "${preflight_args[@]}" || die "preflight stopped the release (above)"
checked() { sed -n "s/^$1=//p" "$work/values"; }
project_version="$(checked project_version)"
release_build="$(checked release_build)"
min_macos="$(checked min_macos)"

sparkle="${SPARKLE_BIN:-}"
sparkle_key_file="${SPARKLE_KEY_FILE:-}"
[ "$phase" = build ] || sparkle_key_file_ok "$sparkle_key_file" || exit 1

framework_src="$chromium_framework"
gpui_tree=""
port_sha=""
if [ "$phase" = sign ]; then
  port_sha="${GPUI_PORT_SHA:-}"
  [ -n "$port_sha" ] || die "--phase sign checks the GPUI build against the port commit it was built from: set GPUI_PORT_SHA to that commit (fetched into this checkout), which it reads as data and never runs"
else
  gpui_tree="$(cd "${GPUI_TREE:-$root}" && pwd -P)"
  [ -x "$gpui_tree/scripts/build-gpui-macos.sh" ] && [ -x "$gpui_tree/engine/engine-key.sh" ] && [ -f "$gpui_tree/engine/patches/build/env.sh" ] \
    || die "$gpui_tree holds no GPUI port: set GPUI_TREE to its checkout"
fi
if [ "$phase" != sign ]; then
  if [ -z "${ARDIACORE_FRAMEWORK:-}" ]; then
    framework_src="$("$gpui_tree/scripts/build-gpui-macos.sh" --release --print-framework)" \
      || die "couldn't fetch the prebuilt engine for the GPUI port's engine key (above)"
    export ARDIACORE_FRAMEWORK="$framework_src"
    ARDIACORE_FRAMEWORK_ENGINE="$("$gpui_tree/engine/engine-key.sh" --platform macos)"
    export ARDIACORE_FRAMEWORK_ENGINE
  fi
  [ -n "${ARDIACORE_FRAMEWORK_ENGINE:-}" ] || die "the GPUI app is built against a prebuilt engine: set ARDIACORE_FRAMEWORK_ENGINE with ARDIACORE_FRAMEWORK, or neither"
  bundler_help="$("$gpui_tree/scripts/build-gpui-macos.sh" --help 2>&1 || true)"
  for flag in --release --brand --framework --out --skip-build --print-framework; do
    grep -q -- "$flag" <<<"$bundler_help" || die "the port's scripts/build-gpui-macos.sh has no $flag: $gpui_tree isn't a port this release path can build"
  done
fi
macos_engine_key() {
  if [ -n "$gpui_tree" ]; then
    "$gpui_tree/engine/engine-key.sh" --platform macos
  elif [ -n "$port_sha" ]; then
    "$root/engine/engine-key.sh" --platform macos "$port_sha"
  else
    "$root/engine/engine-key.sh" --platform macos
  fi
}
if [ "$phase" = sign ]; then
  recorded="${build_input:+$build_input/provenance.txt}"
  port_build_matches "$root" "$port_sha" "${recorded:-$dist/provenance.txt}" "$rc" || die "the GPUI build isn't the one its port commit makes (above)"
fi
[ "$phase" = sign ] && framework_src="$archive/Products/Applications/Ardia.app/Contents/Frameworks/Chromium Framework.framework"
[ "$phase" = sign ] && { [ -d "$archive" ] || die "no $archive: run --phase build first"; }
framework_engine="${ARDIACORE_FRAMEWORK_ENGINE:-}"
if [ "$phase" = build ] || [ "$phase" = all ] || [ "$phase" = sign ]; then
  engine_version="$(chromium_version_of "$framework_src")" || die "the engine's version (above)"
  if [ -n "$gpui_tree" ]; then
    port_chromium_matches "$gpui_tree" "$engine_version" || die "the engine isn't the port's (above)"
  elif [ -n "$port_sha" ]; then
    committed_chromium_matches "$root" "$port_sha" "$engine_version" || die "the engine isn't the port's (above)"
  fi
  engine_floor="${RELEASE_ENGINE_FLOOR:-}"
  shipped_by=""
  if [ -z "$engine_floor" ]; then
    [ -s "$base_feed" ] || die "no published appcast to compare the engine with: set RELEASE_ENGINE_FLOOR to the Chromium version people run now"
    read -r shipped_by _ engine_floor < <(python3 -I "$stages/shipped-engine.py" "$base_feed" --exclude "$version") \
      || die "couldn't read which Chromium the newest published release shipped (above): set RELEASE_ENGINE_FLOOR"
  fi
  [ "$(printf '%s\n%s\n' "$engine_floor" "$engine_version" | sort -V | tail -1)" = "$engine_version" ] \
    || die "the GPUI app's engine is Chromium $engine_version, older than the $engine_floor${shipped_by:+ that $shipped_by shipped}: opening people's profiles in it would downgrade them"
  echo "engine: Chromium $engine_version, not older than ${engine_floor}${shipped_by:+ ($shipped_by)}"
fi
provisioning_profile="${RELEASE_PROVISIONING_PROFILE:-}"

notes_body="$work/notes-body.md"
notes="$root/apps/site/src/content/release-notes/$version.md"
notes_video=""
if [ -f "$notes" ]; then
  note() { node "$root/scripts/lib/release-note.mjs" "$notes" "$1"; }
  headline="$(note headline)" || die "$notes: its frontmatter doesn't read (above)"
  notes_video="$(note video)"
  note body > "$notes_body"
elif [ "$rc" = 1 ]; then
  headline="Release candidate $version"
  echo "A release candidate of Ardia $version. Not published." > "$notes_body"
else
  die "no release notes: write apps/site/src/content/release-notes/$version.md first"
fi

dirty="$(git -C "$root" status --porcelain -- version.env apps/browser packages engine scripts/dmg | grep -v ' apps/browser/build' || true)"
if [ -n "$dirty" ]; then
  [ "$rc" = 1 ] || { echo "$dirty" >&2; die "uncommitted changes in version.env or under apps/browser, packages, engine or scripts/dmg (above)"; }
  echo "warning: the candidate includes uncommitted changes:" >&2
  echo "$dirty" >&2
fi

[ -d "$framework_src" ] || die "no ArdiaCore framework at $framework_src (engine/ardiacore/apply.sh, then build chrome_framework)"
[ "$phase" = sign ] || [[ " $(lipo -archs "$framework_src/Versions/Current/Chromium Framework" 2>/dev/null) " == *" arm64 "* ]] \
  || die "the ArdiaCore framework at $framework_src has no arm64 slice"
if [ "$phase" = sign ]; then
  [ -n "$provisioning_profile" ] || die "--phase sign exports the ad hoc archive --phase build made: set RELEASE_PROVISIONING_PROFILE"
elif [ -n "$framework_engine" ]; then
  [ -n "${ARDIACORE_FRAMEWORK:-}" ] || die "ARDIACORE_FRAMEWORK_ENGINE names the engine key (engine/engine-key.sh --platform macos) a prebuilt ARDIACORE_FRAMEWORK was built from; set both or neither"
  head_engine="$(macos_engine_key)"
  [ "$framework_engine" = "$head_engine" ] \
    || die "ARDIACORE_FRAMEWORK_ENGINE is $framework_engine but the GPUI app's macOS engine key is $head_engine: that framework wasn't built from its engine"
fi

engine_source=""
if [ "$phase" != build ]; then
  engine_tree="$(macos_engine_key)"
  if [ -n "$gpui_tree" ]; then
    engine_table="$gpui_tree/packages/ardiacore/prebuilt-engines.tsv"
  else
    engine_table="$work/port-engines.tsv"
    git -C "$root" show "$port_sha:packages/ardiacore/prebuilt-engines.tsv" > "$engine_table" \
      || die "the port commit $port_sha has no packages/ardiacore/prebuilt-engines.tsv"
  fi
  [ -f "$engine_table" ] || die "no engine table at $engine_table"
  if ! awk -v t="$engine_tree" '$1 == t { found = 1 } END { exit !found }' "$engine_table" \
    && awk -v t="$engine_tree" '$1 == t { found = 1 } END { exit !found }' "$ardiacore/prebuilt-engines.tsv"; then
    echo "engine: the port commit's table predates ${engine_tree:0:12}'s row; using the release commit's"
    engine_table="$ardiacore/prebuilt-engines.tsv"
  fi
  read -r engine_release engine_built <<<"$(awk -v t="$engine_tree" '$1 == t { print $2, ($4 == "" ? $1 : $4); exit }' "$engine_table")"
  [ -n "$engine_release" ] \
    || die "$engine_table lists no published engine for this engine key (${engine_tree:0:12}): publish it with scripts/publish-engine.sh, commit the table line, then release"
  case "$engine_release" in engine-*) engine_tag="$engine_release" ;; *) engine_tag="v$engine_release" ;; esac
  [ -n "$engine_release" ] \
    && engine_source="$REPO_URL/releases/download/$engine_tag/ArdiaCore-${engine_built:0:12}-source.tar.xz"
  engine_sha="$(awk -v t="$engine_tree" '$1 == t { print $3; exit }' "$engine_table")"
  curl -fsSL --retry 3 -o "$work/engine.tar.xz" "$REPO_URL/releases/download/$engine_tag/ArdiaCore-${engine_built:0:12}.tar.xz" \
    || die "couldn't download the published engine $engine_tag to compare the build's framework with"
  framework_is_published_engine "$framework_src" "$work/engine.tar.xz" "$engine_sha" \
    || die "the GPUI build's framework isn't the engine its port commit pins (above)"
  echo "engine: the framework's binary is $engine_tag's"

  identity_name="Developer ID Application"
  identity="$(security find-identity -v -p codesigning | awk -v n="$identity_name" 'index($0, n) && !found { print $2; found = 1 }')"
  [ -n "$identity" ] || die "no $identity_name identity"
  load_notary_auth
  notarize=0
  if xcrun notarytool history "${notary_auth[@]}" >/dev/null 2>&1; then
    notarize=1
  elif [ "${ALLOW_UNNOTARIZED:-0}" = 1 ]; then
    echo "warning: no notarytool credentials; the build won't be notarized" >&2
  else
    echo "error: notarytool credentials are missing or invalid (scripts/.notary.env or the '${NOTARY_PROFILE:-ardia}' profile):" >&2
    xcrun notarytool history "${notary_auth[@]}" 2>&1 | awk 'NR <= 2' >&2
    exit 1
  fi
fi

if [ "$phase" != sign ]; then
  rm -rf "$dist"
  mkdir -p "$dist"
  {
    echo "version $version, build $release_build, $channel"
    echo "commit $(git -C "$root" rev-parse HEAD)${dirty:+ + uncommitted changes}"
    python3 -I "$stages/official-plugins.py" describe
    echo "framework $(plutil -extract SCMRevision raw "$framework_src/Versions/Current/Resources/Info.plist" 2>/dev/null)"
    echo "framework built $(stat -f '%Sm' "$framework_src/Versions/Current/Chromium Framework")"
    echo "engine key $(macos_engine_key)"
  } > "$dist/provenance.txt"
  GPUI_TREE="$gpui_tree" "$stages/gpui-archive.sh" "$dist" "$framework_src" "${GPUI_TARGET_DIR:-$gpui_tree/target/release-gpui}" \
    "$version" "$release_build" "$channel" "$min_macos"
fi
if [ "$phase" = build ]; then
  echo
  echo "Built $archive (signed ad hoc); sign it with --phase sign. Official plugins aren't bundled: Install fetches the pinned ones."
  exit 0
fi
if [ "$phase" = sign ] && [ -n "$build_input" ]; then
  rm -rf "$dist"
  mkdir -p "$dist"
  [ -f "$build_input/provenance.txt" ] && [ ! -L "$build_input/provenance.txt" ] || die "no provenance.txt in $build_input"
  cp "$build_input/provenance.txt" "$dist/provenance.txt"
fi

"$stages/export-sign.sh" "$dist" "$archive" "$identity" ${provisioning_profile:+"$provisioning_profile"}
"$stages/verify.sh" "$app" "$archive" "$version" "$release_build"
echo "==> Pack app symbols"
"$root/scripts/lib/pack-symbols.sh" --app "$app" "$archive/dSYMs" "$dist/$(app_symbols_name "$version")" "$dist/$(app_uuids_name "$version")"
[ "$phase" = sign ] || "$stages/launch-check.sh" "$app"
if [ "$notarize" = 1 ]; then
  echo "==> Notarize app"
  "$stages/notarize.sh" "$app" "$dist"
fi
"$stages/package.sh" "$dist" "$version" "$identity"
[ "$notarize" = 1 ] && "$stages/notarize.sh" "$dist/Ardia-$version.dmg" "$dist"

echo "==> Release notes"
notes_args=()
[ "$notarize" = 1 ] && notes_args+=(--notarized)
[ -n "$notes_video" ] && notes_args+=(--video "$notes_video")
[ -n "$engine_source" ] && notes_args+=(--engine-source "$engine_source")
gpui_commit="$(sed -n 's/^gpui port \([0-9a-f]\{40\}\)$/\1/p' "$dist/provenance.txt" | awk 'NR == 1')"
[ -n "$gpui_commit" ] || [ "$rc" = 1 ] || die "the GPUI build's provenance.txt names no committed port (a build of uncommitted changes isn't released)"
[ -z "$gpui_commit" ] || notes_args+=(--app-source "$gpui_commit")
"$stages/notes.sh" "$version" "$notes_body" "$min_macos" ${notes_args[@]+"${notes_args[@]}"} > "$dist/release-notes.md"

[ -n "$sparkle" ] || sparkle="$("$stages/sparkle.sh")/bin" || die "couldn't get Sparkle's tools (above)"
SPARKLE_BIN="$sparkle" SPARKLE_KEY_FILE="$sparkle_key_file" "$stages/appcast.sh" "$dist" "$version" "$headline" "$notes_body" "$base_feed" ${phased:+"$phased"}

echo
[ "$notarize" = 1 ] && echo "Notarized and stapled." || echo "NOT notarized."
[ "$rc" = 1 ] && echo "Release candidate: never publish dist/$version-rc."
[ "$channel" = nightly ] && [ "$rc" = 0 ] && echo "Nightly: publish it with .claude/skills/release/scripts/publish.sh $version (a prerelease; the feed and ardia.dev/nightly follow)."
[ "$phase" = sign ] && echo "Not launched yet: remove the signing keys, then run the launch check (--phase check)."
[ -n "$phased" ] && echo "Phased rollout: $phased s between steps (the appcast item has phasedRolloutInterval; the whole release takes $((phased * 7)) s)."
du -sh "$app" "$dist/Ardia-$version.dmg" "$dist/Ardia-$version.zip" "$dist/appcast.xml" "$dist/release-notes.md"
