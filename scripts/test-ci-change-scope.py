#!/usr/bin/env python3

import importlib.util
from pathlib import Path
import unittest


MODULE_PATH = Path(__file__).with_name("classify-ci-changes.py")
SPEC = importlib.util.spec_from_file_location("classify_ci_changes", MODULE_PATH)
classifier = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(classifier)


class ChangeScopeTests(unittest.TestCase):
    def test_root_dependency_changes_run_every_desktop_lane(self):
        # WE-1211-52, WX-1227-07: a workspace dependency or toolchain bump
        # can affect any desktop.
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"):
            result = classifier.classify([path])
            for lane in ("integration", "kwin", "sway", "ibus", "gnome_extension", "x11", "concurrency"):
                self.assertTrue(result[lane], f"{path} -> {lane}")

    def test_window_trackers_and_x11_run_the_concurrency_lanes(self):
        # WE-1211-51: they run on their own threads and feed the daemon.
        for crate in (
            "backend-kwin-window",
            "backend-ipc-window",
            "backend-cosmic-window",
            "backend-toplevel-window",
            "backend-x11",
            "backend-gnome-window",
            "backend-selection",
            "cli",
            "gui",
        ):
            path = f"crates/{crate}/src/lib.rs"
            self.assertTrue(classifier.classify([path])["concurrency"], path)

    def test_docs_only_keeps_expensive_integrations_out_of_pr(self):
        result = classifier.classify(["docs/GETTING_STARTED.md"])
        self.assertEqual(result, {
            "integration": False,
            "kwin": False,
            "sway": False,
            "ibus": False,
            "gnome_extension": False,
            "x11": False,
            "concurrency": False,
        })

    def test_concurrency_sensitive_changes_run_the_stress_jobs(self):
        for path in (
            "crates/daemon/src/clipboard.rs",
            "crates/daemon/src/recovery.rs",
            "crates/core/src/engine/transaction.rs",
            "crates/backend-ibus/src/lib.rs",
            "crates/backend-evdev/src/lib.rs",
            "crates/cli/src/gnome_input_sources.rs",
            "crates/gui/src/app/setup.rs",
            "crates/backend-gnome-window/src/lib.rs",
            "crates/backend-selection/src/lib.rs",
            "crates/action-broker/src/main.rs",
            "crates/process-supervisor/src/lib.rs",
            "scripts/test-concurrency-faults.sh",
            "Cargo.lock",
        ):
            self.assertTrue(classifier.classify([path])["concurrency"], path)
        # The extension's JavaScript runs only in the GNOME Shell job.
        extension = classifier.classify(["gnome-extension/x/extension.js"])
        self.assertFalse(extension["concurrency"])
        self.assertTrue(extension["gnome_extension"])
        self.assertFalse(classifier.classify(["docs/BACKENDS.md"])["concurrency"])

    def test_every_stress_matrix_package_is_a_concurrency_root(self):
        root = Path(__file__).resolve().parent.parent
        packages = {}
        for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
            for line in manifest.read_text(encoding="utf-8").splitlines():
                if line.startswith("name"):
                    packages[line.split("=", 1)[1].strip().strip('"')] = (
                        f"crates/{manifest.parent.name}"
                    )
                    break
        workflow = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        job = workflow.split("\n  rust-concurrency:\n", 1)[1].split("\n  concurrency-fault-regressions:", 1)[0]
        matrix = job.split("package:\n", 1)[1].split("\n    env:", 1)[0]
        stressed = [line.strip()[2:] for line in matrix.splitlines() if line.strip().startswith("- ")]
        self.assertTrue(stressed)
        for package in stressed:
            self.assertIn(package, packages, package)
            self.assertIn(packages[package], classifier.CONCURRENCY_ROOTS, package)

    def test_shared_core_change_runs_all_desktop_regressions(self):
        result = classifier.classify(["crates/core/src/engine/matching.rs"])
        self.assertTrue(result["integration"])
        self.assertTrue(result["kwin"])
        self.assertTrue(result["sway"])
        self.assertTrue(result["ibus"])
        self.assertTrue(result["x11"])
        self.assertFalse(result["gnome_extension"])

    def test_shared_scenario_changes_run_every_headless_compositor(self):
        for path in (
            "scripts/e2e-lib.sh",
            "scripts/e2e-required-scenarios.txt",
            "crates/e2e/src/bin/sink.rs",
        ):
            result = classifier.classify([path])
            self.assertTrue(result["kwin"], path)
            self.assertTrue(result["sway"], path)
            self.assertTrue(result["x11"], path)
        self.assertTrue(classifier.classify(["scripts/kwin-e2e-session.sh"])["kwin"])

    def test_backend_changes_run_affected_desktop_suites(self):
        ibus = classifier.classify(["crates/backend-ibus/src/lib.rs"])
        self.assertTrue(ibus["integration"])
        self.assertTrue(ibus["ibus"])
        self.assertFalse(ibus["kwin"])
        self.assertFalse(ibus["sway"])

        kwin = classifier.classify(["crates/backend-kwin-window/src/lib.rs"])
        self.assertTrue(kwin["kwin"])
        self.assertFalse(kwin["ibus"])

        x11 = classifier.classify(["crates/backend-x11/src/xtest.rs"])
        self.assertTrue(x11["x11"])
        self.assertTrue(x11["ibus"], "the IBus engine tracks X11 focus with it")
        self.assertFalse(x11["kwin"])
        self.assertFalse(x11["sway"])

        extension = classifier.classify(["gnome-extension/example/extension.js"])
        self.assertTrue(extension["gnome_extension"])
        self.assertTrue(extension["ibus"])
        self.assertFalse(extension["kwin"])

    def test_workflow_changes_force_full_validation(self):
        result = classifier.classify([".github/workflows/ci.yml"])
        self.assertTrue(all(result.values()))

    def test_distribution_and_integration_assets_keep_install_checks(self):
        for path in (
            "debian/rules",
            "desktop/wayexpand-ibus.xml",
            "gnome-extension/example/extension.js",
            "polkit/org.wayexpand.action.policy",
            "systemd/wayexpand.service",
        ):
            with self.subTest(path=path):
                self.assertTrue(classifier.classify([path])["integration"])

    def test_non_pr_events_keep_full_matrix(self):
        result = classifier.classify(["docs/GETTING_STARTED.md"], full=True)
        self.assertTrue(all(result.values()))


if __name__ == "__main__":
    unittest.main()
