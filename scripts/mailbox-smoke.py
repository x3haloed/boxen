#!/usr/bin/env python3
"""Test real daemons/transport/storage against a deterministic backend fixture."""
from smoke_helpers import DaemonCluster, fake_codex
import base64
import hashlib
import json
import pathlib
import secrets
import time

with DaemonCluster(extra_args=["--codex", str(fake_codex())], prefix="boxen-mailbox-") as cluster:
    temporary = str(cluster.root)
    directories = [str(d) for d in cluster.dirs]
    peers, uis, keys, tokens, processes = cluster.peers, cluster.uis, cluster.keys, cluster.tokens, cluster.processes
    target = cluster.target(1)
    start_daemon = cluster.start

    def request(operation, watch=False, i=0, destination=None):
        dest = destination or target
        t = 1 if dest["peer"] == keys[1] else 0
        if watch:
            return cluster.watch(operation, i=i, target=t, address=dest["address"], timeout=10)
        return cluster.operation(operation, i=i, target=t, address=dest["address"], timeout=10)

    def spec(prompt, thread=None):
        ident = secrets.token_hex(32)
        return {"id": ident, "thread_id": thread or ident, "backend": "codex", "cwd": temporary, "model": "fixture", "prompt": prompt}

    def collect(ident, after=0):
        return cluster.collect(ident, after=after, timeout=10)

    def rejected(operation, text=None, **kwargs):
        cluster.rejected(lambda: request(operation, **kwargs), text=text)

    def resident(name,auto=True):
        return request({"op":"resident_create","spec":{"id":secrets.token_hex(32),"name":name,"cwd":temporary,"model":"fixture","auto_activate":auto}})

    def send(resident_id,body,client,ident=None):
        operation={"op":"mailbox_send","client_id":client,"message":{"id":ident or secrets.token_hex(32),"to":{"type":"resident","id":resident_id},"subject":"Test mail","body":body}}
        return request(operation),operation

    def runs(resident_id):
        return [r for r in request({"op":"list"}) if r["record"]["spec"].get("resident_id")==resident_id]

    def wait_runs(resident_id,count):
        deadline=time.monotonic()+10
        while time.monotonic()<deadline:
            incoming=runs(resident_id)
            if len(incoming)>=count:return incoming
            time.sleep(.03)
        raise AssertionError("resident did not activate")

    def inbox(client):
        deadline=time.monotonic()+25
        while request({"op":"mailbox_status"})["network_pending"]:
            assert time.monotonic()<deadline,"Cross-machine replies did not reach destination";time.sleep(.1)
        return request({"op":"client_inbox","client_id":client},destination={"peer":keys[0],"address":""})["messages"]
    def activate(resident_id,directions=""):
        return request({"op":"resident_activate","id":resident_id,"activation_id":secrets.token_hex(32),"directions":directions})
    clients=[secrets.token_hex(32),secrets.token_hex(32)]
    try:
        r=resident("Mail resident",False);ident=r["id"]
        assert r["communication"]=="mailbox" and r["mailbox"]=={"type":"resident","id":ident}
        assert runs(ident)==[]
        messages=[]
        for body,client in [("SILENT one",clients[0]),("REPLY one",clients[1]),("SILENT two",clients[0])]:
            message,operation=send(ident,body,client);messages.append(message)
            assert request(operation)==message
            assert message["sender"]=={"type":"client","machine":keys[0],"id":client}
            assert message["accepted_on"]==keys[1]
        assert runs(ident)==[]
        rejected({**operation,"message":{**operation["message"],"body":"changed"}},"different input")
        rejected({**operation,"message":{**operation["message"],"id":secrets.token_hex(32),"sender":{"type":"resident","id":ident}}})
        assert len(request({"op":"resident_inbox","id":ident},i=1,destination={"peer":keys[1],"address":""})["messages"])==3
        first=activate(ident)
        assert first["record"]["mailbox"]["message_ids"]==[m["id"] for m in messages]
        assert "activation_input_seq" not in first
        events,final=collect(first["record"]["spec"]["id"])
        assert final["status"]=="completed"
        first_input=next(e["seq"] for e in events if e["kind"]=="activation_input")
        assert final["activation_input_seq"]==first_input
        presented=request({"op":"resident_inbox","id":ident})["messages"]
        assert all(m["activation_input"]=={"run_id":first["record"]["spec"]["id"],"seq":first_input} for m in presented)
        assert any(e["data"].get("params",{}).get("delta")=="PRIVATE_NARRATION_ONLY" for e in events)
        assert inbox(clients[0])==[]
        replies=inbox(clients[1]);assert len(replies)==1
        assert replies[0]["body"]=="DELIVERED_EXPLICIT_REPLY"
        assert replies[0]["in_reply_to"]==messages[1]["id"]
        assert replies[0]["sender"]=={"type":"resident","id":ident}
        rejected({"op":"thread_result","id":first["record"]["spec"]["id"]},"mailboxes")
        rejected({"op":"start","spec":{"id":secrets.token_hex(32),"resident_id":ident,"thread_id":ident,"backend":"codex","cwd":temporary,"model":"fixture","prompt":"direct request"}},"mailbox")
        print("PASS three queued messages form one batch, two correspondents receive only explicit selective sends, retry deduplication and no narration delivery")

        free=activate(ident,"MAIL_THREAD MAIL_BAD_SEND")
        events,final=collect(free["record"]["spec"]["id"])
        assert final["status"]=="completed" and final["record"]["mailbox"]["message_ids"]==[]
        assert any(e["kind"]=="resident_tool_result" and e["data"].get("tool")=="boxen_thread_result" and e["data"]["result"].get("response")=="Fixture result" for e in events)
        assert len(inbox(clients[1]))==1 and inbox(clients[0])==[]
        print("PASS independent activation, optional reply, explicit send rejection and distinct anonymous thread request/response tools")

        recovery_client = secrets.token_hex(32)
        incoming, _ = send(ident, "RECOVER_REPLY", recovery_client)
        attempt = activate(ident)
        assert collect(attempt["record"]["spec"]["id"])[1]["status"] == "completed"
        recovered = inbox(recovery_client)
        assert [m["body"] for m in recovered] == ["Original draft", "Intentional follow-up"]
        assert all(m["in_reply_to"] == incoming["id"] for m in recovered)
        assert recovered[0]["sender"] == {"type": "resident", "id": ident}
        assert "attachment_request" not in recovered[0]
        original = b"# Resident attachment\nOriginal bytes.\n"
        file, = recovered[0]["attachments"]
        assert file == {"name": "review-fixture.md", "size": len(original),
                        "digest": hashlib.sha256(original).hexdigest()}
        downloaded = request({"op": "attachment", "action": "read", "file": file, "offset": 0},
                             destination={"peer": keys[0], "address": ""})
        assert base64.b64decode(downloaded["data"]) == original
        print("PASS Codex reply attachment delivery and byte recovery after source removal, exact retry, and deliberate follow-up")

        recipient=resident("Recipient resident")
        send(ident,"RELAY:"+recipient["id"],clients[0])
        relay_run=activate(ident)
        assert collect(relay_run["record"]["spec"]["id"])[1]["status"]=="completed"
        delivered=wait_runs(recipient["id"],1)[0]
        assert collect(delivered["record"]["spec"]["id"])[1]["status"]=="completed"
        recipient_mail=request({"op":"resident_inbox","id":recipient["id"]})["messages"]
        assert len(recipient_mail)==1 and recipient_mail[0]["sender"]=={"type":"resident","id":ident}
        assert len(runs(recipient["id"]))==1
        print("PASS explicit resident-to-resident mail activates the destination without automatic reply loops")

        drain_trace=pathlib.Path(temporary)/"mailbox-drained.jsonl"
        request({"op":"log_file","path":str(drain_trace),
                 "filter":{"level":"debug","events":["mailbox.activation_drained"]}})
        auto=resident("Automatic resident");aid=auto["id"];assert auto["auto_activate"]
        initial,_=send(aid,"SLOW SILENT",clients[0])
        active=wait_runs(aid,1)[0]
        with request({"id":active["record"]["spec"]["id"],"after":0},watch=True) as stream:
            for line in stream:
                if json.loads(line)["snapshot"]["status"]=="running":break
        more=[send(aid,"SILENT queued "+str(i),clients[i%2])[0] for i in range(5)]
        assert len(runs(aid))==1
        assert collect(active["record"]["spec"]["id"])[1]["status"]=="completed"
        follow=wait_runs(aid,2)[-1]
        assert follow["record"]["mailbox"]["message_ids"]==[m["id"] for m in more]
        assert collect(follow["record"]["spec"]["id"])[1]["status"]=="completed"
        assert len(runs(aid))==2
        assert inbox(clients[0])==[]
        print("PASS default automatic activation, serialized canonical execution and coalesced mail arriving during a run")

        deadline=time.monotonic()+10
        while True:
            drained=[]
            if drain_trace.exists():
                retained=drain_trace.read_text()
                drained=[json.loads(line) for line in retained.split("\n")[:-1]]
            if any(row.get("context",{}).get("thread_id")==aid and row["fields"]["intake_sequence"]==more[-1]["seq"]
                   for row in drained):
                break
            assert time.monotonic()<deadline,"Dispatcher did not observe a drained mailbox"
            time.sleep(.05)
        interrupted_message,_=send(aid,"SLOW SILENT crash",clients[0])
        active=wait_runs(aid,3)[-1]
        with request({"id":active["record"]["spec"]["id"],"after":0},watch=True) as stream:
            for line in stream:
                if json.loads(line)["snapshot"]["status"]=="running":break
        pending,_=send(aid,"SILENT after restart",clients[1])
        processes[1].kill();processes[1].wait(timeout=5)
        journal=pathlib.Path(directories[1],"mailboxes/events.jsonl")
        with journal.open("ab") as file:file.write(b'{"seq":')
        tokens[1]=start_daemon(1)
        recovered=wait_runs(aid,4)[-1]
        assert recovered["record"]["mailbox"]["message_ids"]==[pending["id"]]
        events,final=collect(recovered["record"]["spec"]["id"])
        assert final["status"]=="completed" and any(e["kind"]=="recovery_notice" for e in events)
        old=next(r for r in runs(aid) if r["record"]["spec"]["id"]==active["record"]["spec"]["id"])
        assert old["status"]=="interrupted"
        assert old["record"]["mailbox"]["message_ids"]==[interrupted_message["id"]]
        restored={m["id"]:m for m in request({"op":"resident_inbox","id":ident})["messages"]}
        assert all(restored[m["id"]]["activation_input"]=={"run_id":first["record"]["spec"]["id"],"seq":first_input} for m in messages)
        all_ids=[m for r in runs(aid) for m in r["record"]["mailbox"]["message_ids"]]
        assert all_ids.count(interrupted_message["id"])==1 and all_ids.count(pending["id"])==1
        assert len(inbox(clients[1]))==1
        print("PASS new intake wakes a drained mailbox; crash/torn-tail recovery preserves batch ownership and never replays interrupted work")

        huge,_=send(aid,"\x01"*(32*1024),clients[0])
        last=wait_runs(aid,5)[-1]
        assert huge["id"] in last["record"]["mailbox"]["message_ids"]
        assert collect(last["record"]["spec"]["id"])[1]["status"]=="completed"
        print("PASS maximum-size escaped message produces bounded executable activation input")

        processes[-1].kill();processes[-1].wait(timeout=5)
        with journal.open("ab") as file:file.write(b'{"seq":999999,"kind":"broken"}\n')
        damaged=journal.read_bytes()
        tokens[1]=start_daemon(1)
        status=request({"op":"mailbox_status"})
        assert not status["available"] and status["issue"]
        assert journal.read_bytes()==damaged
        assert (journal.parent/"incidents.jsonl").exists()
        assert request({"op":"resident_get","id":ident})["name"]=="Mail resident"
        rejected({"op":"resident_inbox","id":ident},"unavailable")
        ordinary=spec("ordinary work remains available")
        request({"op":"start","spec":ordinary})
        assert collect(ordinary["id"])[1]["status"]=="completed"
        assert request({"op":"thread_result","id":ordinary["id"]})["response"]=="Fixture result"
        print("PASS mailbox corruption is isolated with preserved evidence and durable incident while ordinary workloads stay available")
    finally:
        pass
