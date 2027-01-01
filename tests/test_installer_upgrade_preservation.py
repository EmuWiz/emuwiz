#!/usr/bin/env python3
"""Upgrade preservation and release integrity regressions for install.sh.

Every case runs a private copy of install.sh against a synthetic bundle and a
disposable HOME, data and prefix tree. Interruptions are deterministic: a
private installer copy is edited to SIGKILL its own process group at an exact
point. Nothing here touches a real installation.
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
OLD_CLI = b"#!/bin/sh\necho old-cli\n"
NEW_CLI = b"#!/bin/sh\necho new-cli, a longer release than before\n"
OLD_GUI = b"#!/bin/sh\necho old-gui\n"
NEW_GUI = b"#!/bin/sh\necho new-gui\n"
USER_DATA = {
    ".config/emuwiz/config.toml": b"mount_root = '/srv/user-owned'\n",
    ".local/share/emuwiz/library.sqlite3": b"SQLite format 3\x00 synthetic user database\n",
    "roms/Game (Europe).zip": b"PK synthetic game file\n",
    "saves/game.srm": b"synthetic save\n",
}
KILL_GROUP = "os.killpg(os.getpgid(0), 9)"


def sha(data):
    return hashlib.sha256(data).hexdigest()


class UpgradePreservationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="emuwiz-upgrade-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bundle = self.root / "bundle"
        (self.bundle / "bin").mkdir(parents=True)
        self.script = self.bundle / "install.sh"
        shutil.copyfile(ROOT / "install.sh", self.script)
        (self.bundle / "assets").mkdir()
        for asset_dir in ("branding", "linux"):
            shutil.copytree(ROOT / "assets" / asset_dir, self.bundle / "assets" / asset_dir)
        shutil.copyfile(ROOT / "config.toml.example", self.bundle / "config.toml.example")
        self.home = self.root / "home"
        self.home.mkdir()
        for relative, data in USER_DATA.items():
            path = self.home / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        self.bin = self.root / "installed-bin"
        self.data = self.home / ".local/share"
        self.directory = self.data / "emuwiz-installer"
        self.previous = self.directory / "previous"
        self.journal = self.directory / "upgrade-pending"
        self.tmp = self.root / "tmp"
        self.tmp.mkdir()
        self.env = dict(os.environ, HOME=str(self.home), XDG_DATA_HOME=str(self.data),
                        TMPDIR=str(self.tmp))
        self.env.pop("EMUWIZ_CONFIG_HOME", None)
        self.env.pop("XDG_CONFIG_HOME", None)

    # -- fixtures -----------------------------------------------------------

    def release(self, cli, gui, sums=True):
        (self.bundle / "bin/emuwiz-cli").write_bytes(cli)
        (self.bundle / "bin/emuwiz").write_bytes(gui)
        for name in ("emuwiz-cli", "emuwiz"):
            os.chmod(self.bundle / "bin" / name, 0o755)
        if sums:
            self.write_sums()
        else:
            (self.bundle / "SHA256SUMS").unlink(missing_ok=True)

    def write_sums(self, extra=()):
        records = []
        for path in sorted(self.bundle.rglob("*")):
            relative = path.relative_to(self.bundle).as_posix()
            if path.is_file() and not path.is_symlink() and relative != "SHA256SUMS":
                records.append(f"{sha(path.read_bytes())}  {relative}")
        records.extend(extra)
        (self.bundle / "SHA256SUMS").write_text("\n".join(records) + "\n")

    def run_install(self, *flags, new_session=False):
        result = subprocess.run(
            ["sh", str(self.script), "--prefix", str(self.bin), *flags],
            env=self.env, stdin=subprocess.DEVNULL, capture_output=True,
            encoding="utf-8", errors="surrogateescape", timeout=60, start_new_session=new_session,
        )
        self.assert_user_data_untouched()
        return result

    def hook(self, marker, mutation):
        script = self.script.read_text()
        self.assertEqual(script.count(marker), 1, marker)
        self.script.write_text(script.replace(marker, mutation + "\n" + marker))
        self.write_sums()

    def unhook(self):
        shutil.copyfile(ROOT / "install.sh", self.script)
        self.write_sums()

    def installed_old(self):
        self.release(OLD_CLI, OLD_GUI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.old_manifest = (self.directory / "manifest").read_bytes()

    def assert_user_data_untouched(self):
        for relative, data in USER_DATA.items():
            self.assertEqual((self.home / relative).read_bytes(), data, relative)

    def assert_old_install_intact(self):
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)
        self.assertEqual((self.bin / "emuwiz").read_bytes(), OLD_GUI)
        self.assertEqual((self.directory / "manifest").read_bytes(), self.old_manifest)

    def kept(self, slot, data=None):
        return self.previous / {"bin-emuwiz-cli": "emuwiz-cli", "bin-emuwiz": "emuwiz"}[slot]

    def older_kept(self, slot, data):
        """Where installers up to dev.10.8-r13 kept a copy."""
        return self.previous / f"{slot}.{sha(data)}"

    def restore_command(self, stderr):
        commands = [line.strip() for line in stderr.splitlines() if line.strip().startswith("cp -- ")]
        self.assertEqual(len(commands), 1, stderr)
        return commands[0]

    # -- clean install, upgrade, reinstall -----------------------------------

    def test_clean_install_keeps_nothing_and_leaves_no_journal(self):
        self.release(NEW_CLI, NEW_GUI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified", result.stdout)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertFalse(self.previous.exists())
        self.assertFalse(self.journal.exists())

    def test_upgrade_keeps_the_exact_previous_binary(self):
        self.installed_old()
        self.release(NEW_CLI, OLD_GUI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)
        # The unchanged GUI is kept too: what is kept is one whole version.
        self.assertEqual(sorted(p.name for p in self.previous.iterdir()), ["emuwiz", "emuwiz-cli", "version.txt"])
        self.assertEqual(self.kept("bin-emuwiz").read_bytes(), OLD_GUI)
        self.assertFalse(self.journal.exists())
        self.assertIn(f"Kept the previous version (version not recorded) in {self.previous}.", result.stdout)
        self.assertNotIn("Older copies", result.stdout)
        self.assertIn(f"bin-emuwiz-cli file {sha(NEW_CLI)}", (self.directory / "manifest").read_text())
        self.assertEqual(oct(self.previous.stat().st_mode & 0o777), "0o700")

    def test_identical_reinstall_keeps_nothing(self):
        self.installed_old()
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.previous.exists())

    def test_repeated_upgrades_keep_exactly_one_previous_version(self):
        def cli(n):
            return f"#!/bin/sh\necho 'emuwiz-cli dev.{n} (commit abcdef{n}{n})'\n".encode()

        def gui(n):
            return b"#!/bin/sh\n" + b"#" * (1000 * n) + b"\n"

        self.release(cli(1), gui(1))
        self.assertEqual(self.run_install().returncode, 0)
        for n in (2, 3, 4, 5):
            self.release(cli(n), gui(n))
            result = self.run_install()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"Kept the previous version (dev.{n - 1}, commit abcdef{n - 1}{n - 1})", result.stdout)
            self.assertEqual(sorted(p.name for p in self.previous.iterdir()), ["emuwiz", "emuwiz-cli", "version.txt"])
            self.assertEqual(self.kept("bin-emuwiz-cli").read_bytes(), cli(n - 1))
            self.assertEqual(self.kept("bin-emuwiz").read_bytes(), gui(n - 1))
            self.assertEqual((self.previous / "version.txt").read_text().splitlines()[2:],
                             [f"version dev.{n - 1}", f"commit abcdef{n - 1}{n - 1}",
                              f"sha256 {sha(cli(n - 1))} emuwiz-cli", f"sha256 {sha(gui(n - 1))} emuwiz"])
        # Installing the same version again does not touch what is kept.
        before = {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in self.previous.iterdir()}
        self.assertEqual(self.run_install().returncode, 0)
        self.assertEqual({p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in self.previous.iterdir()}, before)

    def test_copies_kept_by_older_installers_are_left_alone(self):
        self.installed_old()
        self.previous.mkdir(mode=0o700)
        older = {self.older_kept("bin-emuwiz-cli", b"ancient"): b"ancient",
                 self.older_kept("bin-emuwiz", OLD_GUI): OLD_GUI, self.previous / "notes": b"the user's own"}
        for path, data in older.items():
            path.write_bytes(data)
        self.release(NEW_CLI, NEW_GUI)
        for action in ((), ("--uninstall",)):
            result = self.run_install(*action)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"Older copies kept by earlier installers in {self.previous}: 2 file(s)", result.stdout)
            for path, data in older.items():
                self.assertEqual(path.read_bytes(), data)

    def test_interrupted_while_keeping_leaves_the_version_kept_before(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.assertEqual(self.run_install().returncode, 0)
        before = {p.name: p.read_bytes() for p in self.previous.iterdir()}
        third = b"#!/bin/sh\necho third\n"
        self.release(third, third)
        self.hook("            # PREVIOUS-COMPLETE: only now is the version kept before replaced.", "            " + KILL_GROUP)
        self.assertEqual(self.run_install(new_session=True).returncode, -9)
        self.unhook()
        after = {p.name: p.read_bytes() for p in self.previous.iterdir()}
        self.assertEqual({k: v for k, v in after.items() if not k.startswith(".")}, before)
        self.assertEqual(sorted(k for k in after if k.startswith(".")),
                         [".emuwiz-cli.new", ".emuwiz.new", ".version.txt.new"])
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(p.name for p in self.previous.iterdir()), ["emuwiz", "emuwiz-cli", "version.txt"])
        self.assertEqual(self.kept("bin-emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertEqual(self.kept("bin-emuwiz").read_bytes(), NEW_GUI)

    def test_an_older_installer_can_find_the_copy_until_the_upgrade_is_settled(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        for slot, data in (("bin-emuwiz-cli", OLD_CLI), ("bin-emuwiz", OLD_GUI)):
            self.assertEqual(self.older_kept(slot, data).read_bytes(), data)
            self.assertTrue(self.older_kept(slot, data).samefile(self.kept(slot)))
        shutil.copyfile(self.kept("bin-emuwiz-cli"), self.bin / "emuwiz-cli")
        # An older installer's own copy of the GUI has the same name but is another file: it stays.
        self.older_kept("bin-emuwiz", OLD_GUI).unlink()
        self.older_kept("bin-emuwiz", OLD_GUI).write_bytes(OLD_GUI)
        self.assertEqual(self.run_install().returncode, 0)
        self.assertEqual(sorted(p.name for p in self.previous.iterdir()),
                         sorted([self.older_kept("bin-emuwiz", OLD_GUI).name, "emuwiz", "emuwiz-cli", "version.txt"]))

    def test_upgrade_interrupted_under_an_older_installer_is_restorable(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        self.kept("bin-emuwiz-cli").unlink()  # such an installer knows only the checksum name
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        subprocess.run(["sh", "-c", self.restore_command(result.stderr)], check=True)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)
        self.assertEqual(self.run_install().returncode, 0)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)

    def test_uninstall_leaves_kept_versions_and_says_so(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.assertEqual(self.run_install().returncode, 0)
        result = self.run_install("--uninstall")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.bin / "emuwiz-cli").exists())
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)
        self.assertIn(f"The previous version kept by the last upgrade remains in {self.previous};", result.stdout)

    # -- release integrity ----------------------------------------------------

    def assert_refused_before_anything(self, result, text):
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(text, result.stderr)
        self.assertIn("nothing was installed or changed", result.stderr)

    def test_modified_package_is_refused_before_anything_is_created(self):
        self.release(NEW_CLI, NEW_GUI)
        (self.bundle / "bin/emuwiz-cli").write_bytes(NEW_CLI + b"# tampered\n")
        result = self.run_install()
        self.assert_refused_before_anything(result, "does not match SHA256SUMS")
        self.assertFalse(self.bin.exists())
        self.assertFalse(self.directory.exists())

    def test_modified_upgrade_package_leaves_the_installed_version_alone(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        (self.bundle / "bin/emuwiz").write_bytes(b"corrupt")
        result = self.run_install()
        self.assert_refused_before_anything(result, "bin/emuwiz does not match")
        self.assert_old_install_intact()
        self.assertFalse(self.previous.exists())

    def test_symlinked_binary_is_refused_even_with_matching_bytes(self):
        self.release(NEW_CLI, NEW_GUI)
        elsewhere = self.root / "elsewhere-cli"
        elsewhere.write_bytes(NEW_CLI)
        (self.bundle / "bin/emuwiz-cli").unlink()
        (self.bundle / "bin/emuwiz-cli").symlink_to(elsewhere)
        result = self.run_install()
        self.assert_refused_before_anything(result, "without following a link")
        self.assertFalse(self.bin.exists())

    def test_symlinked_directory_component_is_refused(self):
        self.release(NEW_CLI, NEW_GUI)
        real = self.root / "real-branding"
        shutil.move(str(self.bundle / "assets/branding"), real)
        (self.bundle / "assets/branding").symlink_to(real)
        result = self.run_install()
        self.assert_refused_before_anything(result, "without following a link")

    def test_traversal_record_is_refused(self):
        self.release(NEW_CLI, NEW_GUI)
        outside = self.root / "outside"
        outside.write_bytes(b"outside")
        self.write_sums(extra=[f"{sha(b'outside')}  ../outside"])
        result = self.run_install()
        self.assert_refused_before_anything(result, "unsafe path")
        self.assertFalse(self.bin.exists())

    def test_absolute_and_malformed_records_are_refused(self):
        for extra, text in (([f"{sha(b'x')}  /etc/passwd"], "unsafe path"),
                            (["not a checksum record"], "invalid or duplicate"),
                            ([f"{sha(NEW_CLI)}  bin/emuwiz-cli"], "invalid or duplicate")):
            with self.subTest(extra=extra):
                self.release(NEW_CLI, NEW_GUI)
                self.write_sums(extra=extra)
                self.assert_refused_before_anything(self.run_install(), text)

    def test_checksum_list_must_cover_both_binaries(self):
        self.release(NEW_CLI, NEW_GUI)
        lines = [l for l in (self.bundle / "SHA256SUMS").read_text().splitlines()
                 if not l.endswith("  bin/emuwiz")]
        (self.bundle / "SHA256SUMS").write_text("\n".join(lines) + "\n")
        self.assert_refused_before_anything(self.run_install(), "does not cover bin/emuwiz")

    def test_package_with_manifest_but_no_checksums_is_refused(self):
        self.release(NEW_CLI, NEW_GUI, sums=False)
        (self.bundle / "manifest.json").write_text("{}\n")
        self.assert_refused_before_anything(self.run_install(), "no SHA256SUMS")
        self.assertFalse(self.bin.exists())

    def test_binary_swapped_after_verification_is_not_installed(self):
        self.release(NEW_CLI, NEW_GUI)
        self.hook('mkdir -p -- "$bin_dir"',
                  f"printf 'swapped\\n' > {self.bundle}/bin/emuwiz-cli")
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)

    def test_snapshot_is_private_and_removed(self):
        self.release(NEW_CLI, NEW_GUI)
        self.assertEqual(self.run_install().returncode, 0)
        self.assertEqual(list(self.tmp.iterdir()), [])

    # -- integrity policy: refuse unchecked by default -------------------------

    DEV = "--developer-unchecked-install"

    def test_both_files_missing_is_refused_by_default(self):
        self.release(NEW_CLI, NEW_GUI, sums=False)
        result = self.run_install()
        self.assert_refused_before_anything(result, "ships no SHA256SUMS")
        self.assertIn(self.DEV, result.stderr)
        self.assertFalse(self.bin.exists())
        self.assertFalse(self.directory.exists())

    def test_both_files_missing_refusal_also_protects_an_upgrade(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI, sums=False)
        self.assert_refused_before_anything(self.run_install(), "ships no SHA256SUMS")
        self.assert_old_install_intact()
        self.assertFalse(self.previous.exists())

    def test_removing_checksums_from_a_release_is_refused_even_in_developer_mode(self):
        self.release(NEW_CLI, NEW_GUI)
        (self.bundle / "manifest.json").write_text("{}\n")
        self.write_sums()
        (self.bundle / "SHA256SUMS").unlink()
        for flags in ((), (self.DEV,)):
            with self.subTest(flags=flags):
                result = self.run_install(*flags)
                self.assert_refused_before_anything(result, "manifest.json but no SHA256SUMS")
                self.assertNotIn("DEVELOPER UNCHECKED", result.stderr)
                self.assertFalse(self.bin.exists())

    def test_official_release_is_verified_without_any_flag(self):
        self.release(NEW_CLI, NEW_GUI)
        (self.bundle / "manifest.json").write_text("{}\n")
        self.write_sums()
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified", result.stdout)
        self.assertNotIn("DEVELOPER UNCHECKED", result.stderr)

    def test_developer_flag_never_relaxes_a_tree_with_checksums(self):
        self.release(NEW_CLI, NEW_GUI)
        (self.bundle / "bin/emuwiz-cli").write_bytes(b"tampered")
        result = self.run_install(self.DEV)
        self.assert_refused_before_anything(result, "does not match SHA256SUMS")
        self.assertNotIn("DEVELOPER UNCHECKED", result.stderr)
        self.release(NEW_CLI, NEW_GUI)
        self.write_sums(extra=["malformed record"])
        self.assert_refused_before_anything(self.run_install(self.DEV), "invalid or duplicate")
        self.release(NEW_CLI, NEW_GUI)
        result = self.run_install(self.DEV)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified", result.stdout)
        self.assertNotIn("DEVELOPER UNCHECKED", result.stderr)

    def test_explicit_developer_opt_in_installs_with_a_prominent_warning(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI, sums=False)
        result = self.run_install(self.DEV)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("WARNING: DEVELOPER UNCHECKED INSTALL", result.stderr)
        self.assertIn("were not verified", result.stdout)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        # Previous-version recovery still applies in developer mode.
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_developer_mode_still_refuses_symlinked_binaries(self):
        self.release(NEW_CLI, NEW_GUI, sums=False)
        elsewhere = self.root / "elsewhere-gui"
        elsewhere.write_bytes(NEW_GUI)
        (self.bundle / "bin/emuwiz").unlink()
        (self.bundle / "bin/emuwiz").symlink_to(elsewhere)
        result = self.run_install(self.DEV)
        self.assertEqual(result.returncode, 1)
        self.assertIn("developer unchecked install refused", result.stderr)
        self.assertIn("without following a link", result.stderr)
        self.assertFalse(self.bin.exists())

    def test_unreadable_binary_is_reported_as_unreadable(self):
        if os.getuid() == 0:
            self.skipTest("root can read mode-000 files")
        self.release(NEW_CLI, NEW_GUI, sums=False)
        os.chmod(self.bundle / "bin/emuwiz", 0)
        result = self.run_install(self.DEV)
        os.chmod(self.bundle / "bin/emuwiz", 0o755)
        self.assertEqual(result.returncode, 1)
        self.assertIn("bin/emuwiz cannot be opened (Permission denied)", result.stderr)
        self.assertFalse(self.bin.exists())

    def test_developer_mode_still_refuses_a_symlinked_binary_directory(self):
        self.release(NEW_CLI, NEW_GUI, sums=False)
        real = self.root / "real-bin"
        shutil.move(str(self.bundle / "bin"), real)
        (self.bundle / "bin").symlink_to(real)
        result = self.run_install(self.DEV)
        self.assertEqual(result.returncode, 1)
        self.assertIn("without following a link", result.stderr)
        self.assertFalse(self.bin.exists())

    def test_developer_mode_installs_the_snapshot_not_a_later_swap(self):
        self.release(NEW_CLI, NEW_GUI, sums=False)
        self.hook('mkdir -p -- "$bin_dir"', f"printf 'swapped\\n' > {self.bundle}/bin/emuwiz-cli")
        (self.bundle / "SHA256SUMS").unlink()
        result = self.run_install(self.DEV)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)

    # -- interruption and recovery ------------------------------------------

    def interrupt_publication(self):
        """Kill the whole installer while the new CLI is half written."""
        self.hook("                    shutil.copyfileobj(input_stream, stream)",
                  "                    stream.write(b'PARTIAL'); stream.flush(); " + KILL_GROUP)
        result = self.run_install(new_session=True)
        self.assertEqual(result.returncode, -9, result.stderr)
        self.unhook()

    def test_interrupted_write_leaves_a_verified_restorable_previous_version(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        self.assertTrue((self.bin / "emuwiz-cli").read_bytes().startswith(b"PARTIAL"))
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)
        self.assertTrue(self.journal.exists())
        self.assertEqual((self.directory / "manifest").read_bytes(), self.old_manifest)

        before = (self.bin / "emuwiz-cli").read_bytes()
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not finish. This run changed nothing", result.stderr)
        self.assertIn("holds neither the previous nor the new version", result.stderr)
        self.assertIn(sha(OLD_CLI), result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), before)
        self.assertTrue(self.journal.exists())

        subprocess.run(["sh", "-c", self.restore_command(result.stderr)], check=True)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertEqual((self.bin / "emuwiz").read_bytes(), NEW_GUI)
        self.assertFalse(self.journal.exists())

    def test_interrupted_before_the_manifest_reports_the_unrecorded_new_version(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook("# Compose complete metadata in the pinned directory", "kill -KILL $$")
        self.assertEqual(self.run_install(new_session=True).returncode, -9)
        self.unhook()
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("already holds the new version, which was never recorded", result.stderr)
        self.assertEqual(result.stderr.count("cp -- "), 2)
        for line in result.stderr.splitlines():
            if line.strip().startswith("cp -- "):
                subprocess.run(["sh", "-c", line.strip()], check=True)
        self.assert_old_install_intact()
        self.assertEqual(self.run_install().returncode, 0)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)

    def test_interrupted_after_preserving_resolves_by_itself(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook('manifest_records_tmp="/proc/self/fd/8/$staging_records_name"',
                  "kill -KILL $$")
        self.assertEqual(self.run_install(new_session=True).returncode, -9)
        self.unhook()
        self.assertTrue(self.journal.exists())
        self.assert_old_install_intact()
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertFalse(self.journal.exists())

    def test_missing_preserved_copy_is_reported_not_guessed(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        self.kept("bin-emuwiz-cli", OLD_CLI).unlink()
        self.older_kept("bin-emuwiz-cli", OLD_CLI).unlink()
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("missing or changed, so it cannot be restored from here", result.stderr)
        self.assertNotIn("cp -- ", result.stderr)

    def test_unreadable_journal_refuses(self):
        self.installed_old()
        self.journal.write_bytes(b"bin-emuwiz-cli truncated")
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot be read", result.stderr)
        self.assert_old_install_intact()

    def test_uninstall_after_an_interrupted_upgrade_keeps_the_evidence(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        partial = (self.bin / "emuwiz-cli").read_bytes()
        result = self.run_install("--uninstall")
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not finish", result.stderr)
        self.assertIn("nothing was removed", result.stderr)
        self.assertTrue(self.journal.exists())
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), partial)
        self.assertEqual((self.bin / "emuwiz").read_bytes(), OLD_GUI)
        self.assertTrue((self.directory / "manifest").exists())
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)

    def test_stopped_after_the_manifest_is_complete_needs_no_restore(self):
        marker = "# The manifest now records the new digests, so the upgrade journal is done."
        for mutation in ("kill -KILL $$", 'fail "simulated late failure"'):
            with self.subTest(mutation=mutation):
                self.setUp()
                self.installed_old()
                self.release(NEW_CLI, NEW_GUI)
                self.hook(marker, mutation)
                self.assertNotEqual(self.run_install(new_session=True).returncode, 0)
                self.unhook()
                self.assertTrue(self.journal.exists())
                result = self.run_install()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertNotIn("did not finish", result.stderr)
                self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
                self.assertEqual((self.bin / "emuwiz").read_bytes(), NEW_GUI)
                self.assertFalse(self.journal.exists())

    def test_symlink_at_the_destination_gets_no_restore_command(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        victim = self.root / "victim.txt"
        victim.write_bytes(b"unrelated\n")
        (self.bin / "emuwiz-cli").unlink()
        (self.bin / "emuwiz-cli").symlink_to(victim)
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("is now a symbolic link", result.stderr)
        self.assertNotIn("cp -- ", result.stderr)
        self.assertEqual(victim.read_bytes(), b"unrelated\n")

    def test_directory_at_the_destination_gets_no_restore_command(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        (self.bin / "emuwiz-cli").unlink()
        (self.bin / "emuwiz-cli").mkdir()
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("is no longer a regular file", result.stderr)
        self.assertNotIn("cp -- ", result.stderr)

    def test_missing_journal_line_blocks_the_change(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook('manifest_records_tmp="/proc/self/fd/8/$staging_records_name"',
                  f": > {self.journal}")
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("upgrade journal has no record for bin-emuwiz-cli", result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)

    def test_non_utf8_prefix_upgrades(self):
        self.bin = Path(os.fsdecode(os.fsencode(str(self.root)) + b"/bin-\xff"))
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)
        self.assertEqual(self.kept("bin-emuwiz-cli", OLD_CLI).read_bytes(), OLD_CLI)
        self.assertFalse(self.journal.exists())

    def test_interrupted_non_utf8_prefix_restores(self):
        self.bin = Path(os.fsdecode(os.fsencode(str(self.root)) + b"/bin-\xff"))
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.interrupt_publication()
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not finish", result.stderr)
        subprocess.run([b"sh", b"-c", os.fsencode(self.restore_command(result.stderr))], check=True)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), NEW_CLI)

    def test_torn_manifest_does_not_retire_the_journal(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook("# The manifest now records the new digests, so the upgrade journal is done.",
                  "kill -KILL $$")
        self.assertEqual(self.run_install(new_session=True).returncode, -9)
        self.unhook()
        manifest = self.directory / "manifest"
        text = manifest.read_text()
        self.assertTrue(text.endswith("end\n"))
        manifest.write_text(text[: -len("end\n")])
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not finish", result.stderr)
        self.assertTrue(self.journal.exists())

    # -- refusal when recovery cannot be established --------------------------

    def test_insufficient_space_refuses_with_nothing_changed(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook("JOURNAL = \"upgrade-pending\"", "SPACE_MARGIN = 1 << 62")
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("not enough free space", result.stderr)
        self.assertIn("no installed file was changed", result.stderr)
        self.assert_old_install_intact()

    def test_something_else_at_a_kept_name_refuses(self):
        target = self.root / "target-file"
        target.write_bytes(b"target")
        for name in ("emuwiz-cli", "emuwiz", "version.txt"):
            for kind in ("symlink", "directory"):
                with self.subTest(name=name, kind=kind):
                    self.setUp()
                    self.installed_old()
                    self.release(NEW_CLI, NEW_GUI)
                    self.previous.mkdir(mode=0o700)
                    path = self.previous / name
                    path.symlink_to(target) if kind == "symlink" else path.mkdir()
                    result = self.run_install()
                    self.assertEqual(result.returncode, 1)
                    self.assertIn(f"{path} is not a file; move it away", result.stderr)
                    self.assertEqual(os.listdir(self.previous), [name])
                    self.assertEqual(target.read_bytes(), b"target")
                    self.assert_old_install_intact()

    def test_shared_preserved_directory_refuses(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.previous.mkdir()
        os.chmod(self.previous, 0o777)
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("not private to you", result.stderr)
        self.assert_old_install_intact()

    def test_preserved_copy_removed_before_publication_blocks_the_change(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        self.hook('manifest_records_tmp="/proc/self/fd/8/$staging_records_name"',
                  f"rm -f -- {self.kept('bin-emuwiz-cli', OLD_CLI)}")
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("preserved previous version for bin-emuwiz-cli is missing", result.stderr)
        self.assertEqual((self.bin / "emuwiz-cli").read_bytes(), OLD_CLI)

    def test_symlinked_preserved_directory_is_not_followed(self):
        self.installed_old()
        self.release(NEW_CLI, NEW_GUI)
        target = self.root / "redirected"
        target.mkdir(mode=0o700)
        self.previous.symlink_to(target)
        result = self.run_install()
        self.assertEqual(result.returncode, 1)
        self.assertIn("is not a real directory", result.stderr)
        self.assertEqual(list(target.iterdir()), [])
        self.assert_old_install_intact()


if __name__ == "__main__":
    unittest.main()
