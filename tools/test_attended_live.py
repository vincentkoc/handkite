"""Drive the Rust Live loop through an attended stdio peer and a separate agent."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CLI = Path(__file__).resolve().parents[1] / "target/debug/handkitectl"
PEER = r"""
import json,sys
expected = ["mcp","--selection","/selection","--share-screen","--allow-touch","--transport","usb","--live-app","app.one","--live-app","app.two"]
assert sys.argv[1:] == (expected if scoped else expected[:-2])
app,seq,foreground="app.one",0,True
for raw in sys.stdin:
    q=json.loads(raw)
    if "id" not in q: continue
    if q["method"]=="initialize": r={}
    elif q["method"]=="tools/list":
        r={"tools":[{"name":"handkite_"+t} for t in ["connect","disconnect","status","view","preview","invoke"]]}
    else:
        name,args=q['params']['name'],q['params']['arguments']
        data={}
        if name=="handkite_connect":
            assert args=={"bundle":app}
            data=dict(connected=True,app=app)
            if all_apps: data["all_apps"]=True
        elif name=="handkite_disconnect": data=dict(connected=False)
        elif name in ("handkite_view","handkite_invoke"):
            if name=="handkite_invoke":
                assert args.pop("frame")==str(seq)
                action,target,value=[("tap","a",""),("text","a","abc"),("key","a","enter"),("swipe","a","up"),("home","",""),("launch","","app.two")][seq-1]
                assert args==dict(action=action,target=target,value=value)
                foreground=action!="home"
                if action=="launch": app=value
                data=dict(delivery="acknowledged",effect="changed")
            seq+=1
            data.update(bundle=app,foreground=foreground,revision=seq,frame=str(seq),nodes=[],targets=[dict(label="Edit",target_id="a",text_only=False)] if foreground else [])
        else:
            assert name=="handkite_preview" and 0<=args["level"]<=2
            if seq==1:
                import time
                time.sleep(0.23)
        r=dict(isError=False,content=[dict(type="text",text=json.dumps(data))])
        if name=="handkite_preview":r["content"].append(dict(type="image",mimeType="image/jpeg",data="/9j/2Q=="))
    print(json.dumps(dict(jsonrpc="2.0",id=q["id"],result=r)),flush=True)
"""

AGENT = """
import json,sys
def read():return json.loads(sys.stdin.readline())
assert read()["video"]
for i,cmd in enumerate([dict(type="tap",label="Edit"),dict(type="text",target_id="a",text="abc"),dict(type="key",target_id="a",key="enter"),dict(type="swipe",target_id="a",direction="up"),dict(type="home"),dict(type="launch",bundle="app.two")]):
    v=read()
    assert v["revision"]==i+1 and "frame" not in v and v["backend"]=="attended"
    if i!=5:cmd["frame_id"]=read()["frame_id"]
    if i==0:
        import time
        time.sleep(0.05)
    print(json.dumps(dict(cmd,revision=v["revision"],view_id=v["view_id"])),flush=True)
assert read()["app"]=="app.two"
print('{"type":"stop"}',flush=True)
"""


@unittest.skipUnless(CLI.is_file(), "build handkitectl")
class AttendedLive(unittest.TestCase):
    def exercise(self, agent, *, scoped=True, all_apps=False):
        with tempfile.TemporaryDirectory() as root:
            peer = Path(root) / "hkr"
            flags = f"scoped={scoped!r}\nall_apps={all_apps!r}\n"
            peer.write_text(f"#!{sys.executable}\n" + flags + PEER)
            peer.chmod(0o700)
            return subprocess.run(
                [
                    CLI,
                    "live",
                    "--attended",
                    peer,
                    "/selection",
                    "app.one",
                    *(["--also", "app.two"] if scoped else []),
                    "--allow-input",
                    "--share-screen",
                    "--usb",
                    "--agent",
                    sys.executable,
                    "-c",
                    agent,
                ],
                capture_output=True,
                timeout=12,
            )

    def test_one_session(self):
        result = self.exercise(AGENT)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {"steps": 6, "status": "agent_stopped"})

    def test_launch_unlisted_app_requires_all_apps_on_connection(self):
        self.assertNotEqual(self.exercise(AGENT, scoped=False).returncode, 0)
        result = self.exercise(AGENT, scoped=False, all_apps=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["steps"], 6)

    def test_stale_video(self):
        result = self.exercise(AGENT.replace('read()["frame_id"]', 'read()["frame_id"] + 1'))
        self.assertNotEqual(result.returncode, 0)
