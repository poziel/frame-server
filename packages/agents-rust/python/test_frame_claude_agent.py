"""Offline protocol tests: no SDK install, CLI, credentials, or AI requests."""
import asyncio
import unittest
from dataclasses import dataclass
from types import SimpleNamespace

from frame_claude_agent import Bridge, Session, fork_through, transcript_boundary


def message(name, **fields):
    return type(name, (), {"__init__": lambda self: self.__dict__.update(fields)})()


class FakeClient:
    def __init__(self, options):
        self.options = options
        self.messages = []
        self.connected = False
        self.owner = None

    async def connect(self):
        self.owner = asyncio.current_task()
        self.connected = True

    async def get_server_info(self):
        return {"models": [{"value":"artist","displayName":"Artist"}]}

    async def disconnect(self):
        assert self.owner == asyncio.current_task()
        self.connected = False

    async def query(self, text):
        self.text = [item async for item in text] if hasattr(text, '__aiter__') else text

    async def receive_response(self):
        for m in self.messages:
            yield m

    async def interrupt(self):
        pass

    async def set_permission_mode(self, mode):
        assert self.owner == asyncio.current_task()
        if getattr(self, "reject_mode", False):
            raise ValueError("Provider declined mode")
        self.options.permission_mode = mode


SDK = SimpleNamespace(ClaudeSDKClient=FakeClient,
                      ClaudeAgentOptions=lambda **kw: SimpleNamespace(**kw),
                      PermissionResultAllow=lambda **kw: {"behavior": "allow", **kw},
                      PermissionResultDeny=lambda **kw: {"behavior": "deny", **kw},
                      list_sessions=lambda: [SimpleNamespace(session_id="old", summary="Earlier", cwd=".")])


class BridgeTests(unittest.IsolatedAsyncioTestCase):
    def test_fork_boundary_survives_remapped_ids_and_rejects_wrong_prefix(self):
        source = Session("source", ".")
        before = [SimpleNamespace(type="user", uuid="1", message={"content": "first"}),
                  SimpleNamespace(type="assistant", uuid="2", message={"content": "answer"})]
        after = before + [SimpleNamespace(type="user", uuid="3", message={"content": "later"})]
        cloned = [SimpleNamespace(type=msg.type, uuid="fork-" + msg.uuid, message=msg.message)
                  for msg in before]
        def fork(session, directory, up_to_message_id):
            self.assertEqual((session, directory, up_to_message_id), ("source", ".", "2"))
            return SimpleNamespace(session_id="cloned")

        sdk = SimpleNamespace(
            get_session_messages=lambda session, **_: after if session == "source" else cloned,
            fork_session=fork,
        )
        boundary = transcript_boundary(before)
        self.assertEqual(fork_through(sdk, source, boundary), "cloned")
        cloned[1].message = {"content": "wrong"}
        with self.assertRaisesRegex(ValueError, "did not confirm"):
            fork_through(sdk, source, boundary)

    async def test_ephemeral_skips_claude_transcripts_and_prompt_history(self):
        info = await self.bridge.create({"cwd": ".", "ephemeral": True, "appToolsOnly": True})
        options = self.bridge.sessions[info["id"]].client.options
        self.assertEqual(options.extra_args, {"strict-mcp-config": None, "no-session-persistence": None})
        self.assertEqual(options.env["CLAUDE_CODE_SKIP_PROMPT_HISTORY"], "1")
        with self.assertRaisesRegex(ValueError, "cannot be resumed"):
            await self.bridge.create({"cwd": ".", "ephemeral": True, "resumeId": "old"})

    async def test_permission_modes_are_opt_in_and_confirmed_by_the_sdk(self):
        self.assertIsNone(await self.bridge.dispatch("session/permissions", {"sessionId": self.s.id}))
        info = await self.bridge.create({"cwd": ".", "enablePermissionModes": True})
        params = {"sessionId": info["id"]}
        client = self.bridge.sessions[info["id"]].client
        advertised = await self.bridge.dispatch("session/permissions", params)
        self.assertEqual(advertised["activeMode"], "default")
        self.assertEqual([mode["id"] for mode in advertised["modes"]], ["default", "acceptEdits"])
        with self.assertRaises(ValueError):
            await self.bridge.dispatch("session/setPermissionMode", {**params, "mode": "bypassPermissions"})
        updated = await self.bridge.dispatch("session/setPermissionMode", {**params, "mode": "acceptEdits"})
        self.assertEqual(updated, {"activeMode": "acceptEdits"})
        self.assertEqual(client.options.permission_mode, "acceptEdits")
        client.reject_mode = True
        with self.assertRaises(ValueError):
            await self.bridge.dispatch("session/setPermissionMode", {**params, "mode": "default"})
        self.assertEqual((await self.bridge.dispatch("session/permissions", params))["activeMode"], "acceptEdits")

    async def test_app_only_permissions_cannot_be_elevated(self):
        info = await self.bridge.create({"cwd": ".", "appToolsOnly": True, "enablePermissionModes": True})
        self.assertIsNone(await self.bridge.dispatch("session/permissions", {"sessionId": info["id"]}))
        with self.assertRaises(ValueError):
            await self.bridge.dispatch("session/setPermissionMode", {"sessionId": info["id"], "mode": "acceptEdits"})

    async def test_cancel_queued_send_retains_turn_id(self):
        result = asyncio.get_running_loop().create_future()
        self.s.queue.put_nowait((self.bridge.send, ("queued", "test prompt"), result))
        await self.bridge.cancel(self.s)
        self.assertTrue(result.done())
        self.assertEqual(self.normalized("completed")[0]["turnId"], "queued")
        self.assertEqual(self.normalized("completed")[0]["status"], "cancelled")

    async def test_images_are_sent_as_sdk_user_content(self):
        content = [{"type":"text","text":"Reference"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"cG5n"}}]
        await self.bridge.dispatch("turn/send", {"sessionId":self.s.id,"turnId":"image-turn","text":"Reference","content":content})
        self.assertEqual(self.s.client.text[0]["message"]["content"], content)
    async def test_closing_a_native_session_releases_the_sdk_connection(self):
        session = self.s
        await self.bridge.dispatch("session/close", {"sessionId": session.id})
        self.assertFalse(session.client.connected)
        self.assertNotIn(session.id, self.bridge.sessions)
        await self.bridge.dispatch("session/close", {"sessionId": session.id})

    async def test_session_effort_reaches_the_sdk_options(self):
        info = await self.bridge.create({"cwd": ".", "model": "sonnet", "effort": "high"})
        self.assertEqual(self.bridge.sessions[info["id"]].client.options.effort, "high")

    async def test_catalog_discovery_leaves_no_open_session(self):
        previous = set(self.bridge.sessions)
        models = await self.bridge.dispatch("models/discover", {"cwd": "."})
        self.assertEqual([model["value"] for model in models], ["artist"])
        self.assertEqual(set(self.bridge.sessions), previous)

    async def test_models_come_from_connected_sdk_initialization(self):
        result = await self.bridge.dispatch("models/list", {"sessionId": self.info["id"]})
        self.assertEqual(result, [{"value":"artist","displayName":"Artist"}])
    async def test_host_mcp_servers_reach_sdk_options(self):
        servers = {"art": {"type": "stdio", "command": "pixen", "args": ["--ai-mcp-proxy"]}}
        info = await self.bridge.create({"cwd": ".", "mcpServers": servers})
        self.assertEqual(self.bridge.sessions[info["id"]].client.options.mcp_servers, servers)

    async def test_app_only_disables_builtin_tools_and_denies_external_calls(self):
        info = await self.bridge.create({"cwd": ".", "appToolsOnly": True, "mcpServers": {"art": {"command": "pixen"}}})
        s = self.bridge.sessions[info["id"]]
        self.assertEqual(s.client.options.tools, [])
        self.assertEqual(s.client.options.setting_sources, [])
        self.assertEqual(s.client.options.extra_args, {"strict-mcp-config": None})
        s.turn = "test"
        for tool in ["Read", "Bash", "WebFetch", "mcp__other__draw", "Agent"]:
            self.assertEqual((await self.bridge.permission(s, tool, {}, None))["behavior"], "deny")
        self.assertEqual((await self.bridge.permission(s, "mcp__art__draw", {}, None))["behavior"], "allow")

    async def asyncSetUp(self):
        self.events = []
        self.bridge = Bridge(self.events.append, SDK)
        self.info = await self.bridge.create({"cwd": "."})
        self.s = self.bridge.sessions[self.info["id"]]

    async def asyncTearDown(self):
        await self.bridge.shutdown()

    def normalized(self, kind):
        return [e["params"] for e in self.events if e.get("params", {}).get("type") == kind]

    async def test_stream_deduplicates_and_maps_tools_results(self):
        self.s.client.messages = [
            message("StreamEvent", event={"type": "message_start", "message": {"id": "m"}}),
            message("StreamEvent", event={"type": "content_block_delta", "index": 0,
                                         "delta": {"type": "text_delta", "text": "Hello"}}),
            message("AssistantMessage", message_id="m", parent_tool_use_id="parent",
                    content=[{"type": "text", "text": "Hello"},
                             {"type": "tool_use", "id": "tool", "name": "Read", "input": {"path": "a"}}]),
            message("UserMessage", content=[{"type": "tool_result", "tool_use_id": "tool", "content": "ok"}]),
            message("ResultMessage", session_id=self.s.id, is_error=False, usage={"input_tokens": 1}, result="Hello"),
        ]
        await self.bridge.dispatch("turn/send", {"sessionId": self.s.id, "turnId": "t", "text": "hi"})
        self.assertEqual([e["text"] for e in self.normalized("message")], ["Hello"])
        self.assertEqual([e["status"] for e in self.normalized("activity")], ["running", "completed"])
        self.assertEqual(len(self.normalized("completed")), 1)
        self.assertEqual(self.normalized("metadata")[0]["data"], "parent")
        self.assertTrue(self.s.client.connected)

    async def test_approval_and_validation(self):
        self.s.turn = "t"
        task = asyncio.create_task(self.bridge.permission(self.s, "Bash", {"command": "echo hi"}, None))
        await asyncio.sleep(0)
        rid = self.normalized("approval")[0]["requestId"]
        with self.assertRaises(ValueError):
            self.bridge.respond(self.s, rid, {"type": "approval", "decision": "always"})
        self.bridge.respond(self.s, rid, {"type": "approval", "decision": "allow"})
        self.assertEqual((await task)["behavior"], "allow")
        with self.assertRaises(ValueError):
            self.bridge.respond(self.s, rid, {"type": "cancel"})

    async def test_questions_choices_custom_and_cancel(self):
        self.s.turn = "t"
        inputs = {"questions": [{"question": "Pick", "options": [{"label": "One"}, {"label": "Two"}], "multiSelect": True},
                                {"question": "Other", "options": []}]}
        task = asyncio.create_task(self.bridge.permission(self.s, "AskUserQuestion", inputs, None))
        await asyncio.sleep(0)
        rid = self.normalized("questions")[0]["requestId"]
        with self.assertRaises(ValueError):
            self.bridge.respond(self.s, rid, {"type": "answers", "answers": [{"questionId": "0", "choiceIds": ["bad"]}]})
        self.bridge.respond(self.s, rid, {"type": "answers", "answers": [
            {"questionId": "0", "choiceIds": ["0", "1"]},
            {"questionId": "1", "choiceIds": [], "customText": "custom"}]})
        self.assertEqual((await task)["updated_input"]["answers"], {"Pick": "One, Two", "Other": "custom"})
        task = asyncio.create_task(self.bridge.permission(self.s, "Bash", {}, None))
        await asyncio.sleep(0)
        await self.bridge.cancel(self.s)
        self.assertEqual((await task)["behavior"], "deny")
        self.assertFalse(self.s.pending)

    async def test_cancel_drains_and_reuses_session_without_stale_output(self):
        started, released = asyncio.Event(), asyncio.Event()
        async def receive():
            started.set()
            await released.wait()
            yield message("AssistantMessage", content=[{"type": "text", "text": "stale"}])
            yield message("ResultMessage", is_error=False)
        async def interrupt():
            released.set()
        self.s.client.receive_response = receive
        self.s.client.interrupt = interrupt
        send = asyncio.create_task(self.bridge.dispatch("turn/send", {"sessionId": self.s.id, "turnId": "t", "text": "hi"}))
        await started.wait()
        await self.bridge.cancel(self.s)
        await send
        self.assertFalse(self.normalized("message"))
        self.assertEqual(self.normalized("completed")[0]["status"], "cancelled")
        self.assertTrue(self.s.client.connected)
        self.assertIsNone(self.s.task)

    async def test_capabilities_history_and_errors(self):
        self.assertTrue((await self.bridge.dispatch("initialize", {}))["listSessions"])
        self.assertEqual((await self.bridge.dispatch("session/list", {}))[0]["id"], "old")
        await self.bridge.request({"id": 1, "method": "unknown", "params": {"sessionId": self.s.id}})
        self.assertEqual(self.events[-1], {"id": 1, "error": {"message": "Unknown method"}})

    async def test_sdk_dataclass_blocks_keep_their_types(self):
        @dataclass
        class TextBlock:
            text: str
        @dataclass
        class ThinkingBlock:
            thinking: str
        @dataclass
        class AssistantMessage:
            content: list
        self.s.client.messages = [AssistantMessage([TextBlock("Hello"), ThinkingBlock("Considering")])]
        await self.bridge.dispatch("turn/send", {"sessionId": self.s.id, "turnId": "t", "text": "hi"})
        self.assertEqual(self.normalized("message")[0]["text"], "Hello")
        self.assertEqual(self.normalized("thinking")[0]["text"], "Considering")

    async def test_independent_sessions_and_single_choice_validation(self):
        other = await self.bridge.create({"cwd": "other"})
        self.assertNotEqual(self.s.id, other["id"])
        self.s.turn = "t"
        task = asyncio.create_task(self.bridge.permission(self.s, "AskUserQuestion", {
            "questions": [{"question": "Choose", "options": [{"label": "a"}, {"label": "b"}]}]}, None))
        await asyncio.sleep(0)
        rid = self.normalized("questions")[0]["requestId"]
        with self.assertRaises(ValueError):
            self.bridge.respond(self.bridge.sessions[other["id"]], rid, {"type": "cancel"})
        with self.assertRaises(ValueError):
            self.bridge.respond(self.s, rid, {"type": "answers", "answers": [
                {"questionId": "0", "choiceIds": ["0", "1"]}]})
        self.bridge.respond(self.s, rid, {"type": "cancel"})
        self.assertEqual((await task)["behavior"], "deny")


if __name__ == "__main__":
    unittest.main()
