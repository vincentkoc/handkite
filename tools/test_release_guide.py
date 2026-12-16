"""Check the public self-install examples without executing any operator."""

import json
from pathlib import Path
import re
from string import Template
import unittest


ROOT = Path(__file__).resolve().parents[1]
DOCUMENT = (ROOT / "RELEASE.md").read_text()
GUIDE = DOCUMENT.split("## PIN unlock")[0]
PAYLOAD = ["handkited", "handkitectl", "handkite-mcp"]


class ReleaseGuideTests(unittest.TestCase):
    def test_public_guide_contains_no_literal_commit_ids_or_digests(self):
        self.assertNotRegex(DOCUMENT, r"(?<![0-9A-Za-z])(?:[0-9a-f]{40}|[0-9a-f]{64})(?![0-9A-Za-z])")

    def test_private_json_examples(self):
        request, binding = re.findall(r"```json\n(.*?)\n```", GUIDE, re.S)
        digests = {"handkited": "1" * 64, "handkitectl": "2" * 64, "handkite-mcp": "3" * 64}
        request = Template(request).substitute(
            SOURCE_SHA="a" * 40, COMPILER_COMMIT="b" * 40,
            HANDKITED_SHA256=digests["handkited"], HANDKITECTL_SHA256=digests["handkitectl"],
            HANDKITE_MCP_SHA256=digests["handkite-mcp"],
        )
        self.assertLessEqual(len(request.encode()), 16384)
        data = json.loads(request)
        self.assertEqual(set(data), {"source_sha", "target", "rust", "sdk", "candidates"})
        self.assertEqual(data["target"], "aarch64-apple-darwin")
        self.assertRegex(data["source_sha"], r"^[0-9a-f]{40}$")
        self.assertEqual(data["source_sha"], "a" * 40)
        self.assertEqual(set(data["rust"]), {"toolchain", "compiler_commit"})
        self.assertRegex(data["rust"]["compiler_commit"], r"^[0-9a-f]{40}$")
        self.assertEqual(data["rust"]["compiler_commit"], "b" * 40)
        self.assertRegex(data["rust"]["toolchain"], r"^\d+\.\d+\.\d+$")
        self.assertEqual(set(data["sdk"]), {"version", "build"})
        self.assertRegex(data["sdk"]["version"], r"^\d+\.\d+(\.\d+)?$")
        self.assertRegex(data["sdk"]["build"], r"^[A-Za-z0-9]{1,32}$")
        self.assertCountEqual([item["name"] for item in data["candidates"]], PAYLOAD)
        for item in data["candidates"]:
            self.assertEqual(set(item), {"name", "size", "sha256"})
            self.assertIs(type(item["size"]), int)
            self.assertTrue(1 <= item["size"] <= 2**30)
            self.assertRegex(item["sha256"], r"^[0-9a-f]{64}$")
            self.assertEqual(item["sha256"], digests[item["name"]])
        self.assertEqual(json.loads(binding), {
            "schema_version": 1, "device_key": "phone", "usb_id": "test-device",
        })

    def test_build_and_commented_operator_templates(self):
        build, *examples = re.findall(r"```sh\n(.*?)\n```", GUIDE, re.S)
        stage = '--stage "$package_root/artifacts" < "$destination"'
        selected = '--binding-fd 3 3< "$binding" < "$destination"'
        commands = [
            ("release-package", '--source "$source" --output "$package_root" < "$package_input"'),
            ("release-verify", stage),
            ("release-publish", stage),
            ("device-agreement", '--pinned-stdin < "$binding"'),
            ("select-initial", selected),
        ]
        for operation, suffix in [
            ("upgrade", ""), ("rollback", ""),
            ("upgrade", ' --inspect-pending "$journal_sha256"'),
            ("upgrade", ' --resume-pending "$journal_sha256"'),
        ]:
            commands.append(("select-update", (
                f'--operation {operation} --binding-fd 3 --previous-fd 4{suffix} '
                '3< "$binding" 4< "$previous" < "$destination"'
            )))
        commands.extend([("service-stage", selected), ("service-register", selected)])
        self.assertEqual(
            "\n".join(examples).splitlines(),
            [f'# "$bin/handkite-{name}" {args}' for name, args in commands],
        )
        operators = {"handkite-" + name for name, _ in commands}
        self.assertCountEqual(re.findall(r"--bin (\S+)", build), PAYLOAD + sorted(operators))
        for name in operators:
            self.assertTrue((ROOT / "crates/handkite-host/src/bin" / f"{name}.rs").is_file())


if __name__ == "__main__":
    unittest.main()
