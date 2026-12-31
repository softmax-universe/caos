#!/usr/bin/env python3
"""Unit tests for auto-routing `rocaos_mail_bridge.py`."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "scripts" / "rocaos_mail_bridge.py"
spec = importlib.util.spec_from_file_location("rocaos_mail_bridge", SCRIPT_PATH)
assert spec and spec.loader
bridge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bridge)


class RocaosMailBridgeTests(unittest.TestCase):
    def test_keyword_quote_and_section_auto_classification(self) -> None:
        # Keyword classification from generic section
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="origin",
                body="How does uccnim lower ARC-Ownership-BDD and wasm2wasm?",
            ),
            "ucc",
        )
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="verification",
                body="How do M³ and Clavier Specify macros compile to Forematics RPN?",
            ),
            "metamath",
        )
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="data",
                body="How does single-pread delta-base caching behave on the 5,197 caosd objects?",
            ),
            "rocaos",
        )

        # Quoted passage classification when body has no domain keywords
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="verification",
                quoted_text="ucc_dlopen sandboxed SysV ABI .so bridge",
                body="What happens if the host driver symbol is missing?",
            ),
            "ucc",
        )
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="verification",
                quoted_text="rocaos_invariants.mm proves 53 theorems",
                body="Can we add another ring modulus here?",
            ),
            "metamath",
        )

        # Section fallback + #ucc override when explicitly asking about Metamath/Forematics
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="ucc-core",
                tab_id="ucc",
                body="How big is the Stage-0 C11 binary?",
            ),
            "ucc",
        )
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="ucc-cert",
                tab_id="ucc",
                body="How fast does Forematics verify those Metamath RPN proofs?",
            ),
            "metamath",
        )
        self.assertEqual(
            bridge.classify_target_manager(
                None,
                section_id="mm-m4",
                tab_id="metamath",
                body="How are random points sampled in fuse?",
            ),
            "metamath",
        )

    def test_auto_routed_delivery_and_outbound_scrubbing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = {
                "ROCAOS_BRIDGE_BASE_URL": "https://softmax.com/rocaos",
                "ROCAOS_BRIDGE_SECRET": "rocaos-bridge-secret-32-bytes-minimum-test!!",
                "ROCAOS_MANAGER_CID_ROCAOS": "07faf33e-9c12-481d-9f92-050be36edb86",
                "ROCAOS_MANAGER_CID_UCC": "d2247dca-047a-47b3-b6f2-2ff9931aa507",
                "ROCAOS_MANAGER_CID_METAMATH": "060a806e-5ff9-4709-8b7f-fc5d66dd522e",
                "ROCAOS_BRIDGE_STATE_FILE": str(Path(tmp) / "state.json"),
                "ROCAOS_MAIL_BIN": "/bin/echo",
            }

            # Omit target_manager on all 3 messages to exercise pure auto-routing in the bridge
            pending_messages = [
                {
                    "message_id": "msg_1111111111",
                    "thread_id": "thr_aaaaaaaaaa",
                    "section_id": "data",
                    "quoted_text": "5,197 real SHA-1 objects",
                    "kind": "question",
                    "subject": "Captured caosd slab replay",
                    "body": "Can caosd link librocaos.a behind /object without ring math?",
                    "sender": {"name": "Malcolm", "email": "malcolm@softmax.com"},
                },
                {
                    "message_id": "msg_2222222222",
                    "thread_id": "thr_bbbbbbbbbb",
                    "section_id": "verification",
                    "kind": "question",
                    "subject": "Static compilation",
                    "body": "How does uccnim certify ARC-Ownership-BDD passes through unftlc?",
                    "sender": {"name": "David", "email": "david@softmax.com"},
                },
                {
                    "message_id": "msg_3333333333",
                    "thread_id": "thr_cccccccccc",
                    "section_id": "ucc-cert",
                    "kind": "question",
                    "subject": "Verifier speed",
                    "body": "How do Specify macros in Clavier lower to Forematics RPN?",
                    "sender": {"name": "Alpha", "email": "alpha@softmax.com"},
                },
            ]

            acked: list[dict] = []

            class FakeResp:
                def __init__(self, obj: dict) -> None:
                    self._raw = json.dumps(obj).encode("utf-8")

                def read(self) -> bytes:
                    return self._raw

                def __enter__(self) -> "FakeResp":
                    return self

                def __exit__(self, *args: object) -> None:
                    pass

            def fake_opener(req, timeout=15):
                if req.full_url.endswith("/pending"):
                    return FakeResp({"ok": True, "messages": pending_messages})
                if req.full_url.endswith("/ack"):
                    acked.append(json.loads(req.data.decode("utf-8")))
                    return FakeResp({"ok": True})
                if req.full_url.endswith("/reply"):
                    payload = json.loads(req.data.decode("utf-8"))
                    return FakeResp({"ok": True, "echo": payload})
                raise AssertionError(f"Unexpected URL: {req.full_url}")

            sent_cmds: list[list[str]] = []
            envelopes: list[str] = []

            class FakeProc:
                returncode = 0
                stdout = '{"message_id": "iroh_ok_1"}\n'
                stderr = ""

            def fake_runner(cmd, **kwargs):
                sent_cmds.append(cmd)
                idx = cmd.index("--body-file")
                envelopes.append(Path(cmd[idx + 1]).read_text(encoding="utf-8"))
                return FakeProc()

            res = bridge.sync_pending(cfg, opener=fake_opener, runner=fake_runner)
            self.assertEqual(res["delivered"], 3)
            self.assertEqual(res["routed_by_manager"], {"rocaos": 1, "ucc": 1, "metamath": 1})
            self.assertEqual(sent_cmds[0][sent_cmds[0].index("--to-cid") + 1], "07faf33e-9c12-481d-9f92-050be36edb86")
            self.assertEqual(sent_cmds[1][sent_cmds[1].index("--to-cid") + 1], "d2247dca-047a-47b3-b6f2-2ff9931aa507")
            self.assertEqual(sent_cmds[2][sent_cmds[2].index("--to-cid") + 1], "060a806e-5ff9-4709-8b7f-fc5d66dd522e")
            self.assertIn("--from", sent_cmds[0])
            self.assertIn("--title", sent_cmds[0])
            self.assertIn("--author-name", sent_cmds[0])
            self.assertIn("--ship", sent_cmds[0])
            self.assertIn('**Highlighted Passage:** "5,197 real SHA-1 objects"', envelopes[0])
            self.assertEqual(len(acked), 3)

            # Outbound reply stamps maintainer label and blocks leaked local /home paths
            ok_reply = bridge.post_reply(
                cfg,
                thread_id="thr_bbbbbbbbbb",
                body_text="UCC certifies every pass against the 180-axiom N_16 Boolean 4-cube kernel.",
                manager_raw="ucc",
                opener=fake_opener,
            )
            self.assertEqual(ok_reply["echo"]["author_name"], "UCC Maintainer")
            self.assertEqual(ok_reply["echo"]["manager"], "ucc")

            with self.assertRaises(PermissionError):
                bridge.post_reply(
                    cfg,
                    thread_id="thr_bbbbbbbbbb",
                    body_text="See local path /home" + "/ubuntu/secret_dir for details.",
                    manager_raw="ucc",
                    opener=fake_opener,
                )


if __name__ == "__main__":
    unittest.main()
