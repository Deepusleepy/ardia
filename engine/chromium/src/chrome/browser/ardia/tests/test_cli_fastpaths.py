import pathlib
import shutil
import subprocess
import tempfile
import unittest


TESTS = pathlib.Path(__file__).resolve().parent
ROOT = TESTS.parent
STUBS = TESTS / "cli_fastpaths"


@unittest.skipUnless(shutil.which("clang++"), "clang++ is required")
class CliFastpathsTests(unittest.TestCase):
    def run_scenarios(self, sources, passed):
        with tempfile.TemporaryDirectory(prefix="ardia-cli-fastpaths-") as directory:
            executable = pathlib.Path(directory) / "scenarios"
            compiled = subprocess.run(
                [
                    "clang++",
                    "-std=c++20",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-Wno-unused-parameter",
                    "-Wno-unused-private-field",
                    "-g",
                    "-O2",
                    "-fsanitize=address,undefined",
                    "-fno-sanitize-recover=all",
                    "-fno-omit-frame-pointer",
                    "-I",
                    str(STUBS),
                    "-I",
                    str(ROOT.parents[2]),
                    *[str(source) for source in sources],
                    "-o",
                    str(executable),
                ],
                capture_output=True,
                text=True,
                timeout=180,
            )
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = subprocess.run([str(executable)], capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(passed, result.stdout)

    def test_token_commands_forward_verbatim_only_when_every_checked_key_is_unambiguous(self):
        self.run_scenarios(
            [ROOT / "ac_cli_token_command.cc", STUBS / "token_command_scenarios.cc"],
            "token command scenarios passed",
        )

    def test_cdp_session_drops_events_without_copying_them(self):
        self.run_scenarios(
            [ROOT / "ac_cli_cdp.cc", STUBS / "cdp_session_scenarios.cc"],
            "cdp session fastpaths passed",
        )

    def test_page_reads_hit_probes_clicks_and_settles_take_their_fast_paths(self):
        self.run_scenarios(
            [
                ROOT / "ac_cli_page_model.cc",
                ROOT / "ac_cli_page_reader.cc",
                ROOT / "ac_cli_hit_tester.cc",
                ROOT / "ac_cli_hit_probe.cc",
                ROOT / "ac_cli_tab_ops.cc",
                ROOT / "ac_cli_tab_ops_click.cc",
                ROOT / "ac_cli_tab_probe_cache.cc",
                ROOT / "ac_cli_settle.cc",
                ROOT / "ac_cli_settle_calls.cc",
                STUBS / "scenarios.cc",
            ],
            "cli fastpaths scenarios passed",
        )


if __name__ == "__main__":
    unittest.main()
