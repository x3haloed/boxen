#!/usr/bin/env python3
"""Deterministic app-server fixture. Never used by Boxen outside tests."""
import json
import os
import pathlib
import secrets
import sys
import threading
import time
import urllib.request
import http.client
import socket
import urllib.parse

lock = threading.Lock()
cancel = threading.Event()
approved = threading.Event()
thread = "fixture-thread"
import_root = pathlib.Path(os.environ["BOXEN_IMPORT_FIXTURE"]) if os.environ.get("BOXEN_IMPORT_FIXTURE") else None
native_import_id = "019a0000-0000-7000-8000-000000000001"
if import_root:
    thread = native_import_id
responses = {}
response_ready = threading.Condition()
resident_context = None
promoted_bridge = None
work_bridge = None

def mcp_call(method,params=None,ident=1,bridge=None):
    bridge=bridge or promoted_bridge or work_bridge
    payload={'jsonrpc':'2.0','id':ident,'method':method,'params':params or {}}
    r=urllib.request.Request(bridge['url'],data=json.dumps(payload).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+os.environ[bridge['bearer_token_env_var']]})
    with urllib.request.urlopen(r,timeout=15) as response:return json.load(response)

def bridge_rejection_checks():
    endpoint=urllib.parse.urlsplit(promoted_bridge['url'])
    token=os.environ[promoted_bridge['bearer_token_env_var']]
    def probe(method,path,auth,body,delayed=False,stalled=False):
        with socket.create_connection((endpoint.hostname,endpoint.port),timeout=4) as s:
            headers=f'{method} {path} HTTP/1.1\r\nHost: {endpoint.netloc}\r\nContent-Length: {len(body)}\r\n'
            if auth:headers+='Authorization: Bearer '+token+'\r\n'
            s.sendall((headers+'\r\n').encode())
            if not delayed:s.sendall(body)
            response=http.client.HTTPResponse(s);response.begin()
            assert response.status==(405 if auth else 401),response.status
            if delayed and not stalled:s.sendall(body)
            assert response.read()==b''
            if stalled:
                # The server's total request deadline releases the serial handler
                # even while this client keeps an unfinished request open.
                time.sleep(2.2)
                assert mcp_call('ping')['result']=={}
    for auth in [False,True]:
        probe('GET' if auth else 'POST','/wrong' if auth else '/mcp',auth,b'x'*98304)
        probe('GET' if auth else 'POST','/wrong' if auth else '/mcp',auth,b'x'*64,delayed=True)
    probe('POST','/mcp',False,b'x'*64,delayed=True,stalled=True)

def invoke(tool, arguments, number, dynamic=False, discard_receipt=False):
    if not dynamic and (promoted_bridge or (work_bridge and tool in ('boxen_machines','boxen_work','boxen_thread_files','boxen_threads','boxen_knowledge','boxen_campfire'))):
        response=mcp_call('tools/call',{'name':tool,'arguments':arguments},ident=number)
        assert 'result' in response,response
        repeated=mcp_call('tools/call',{'name':tool,'arguments':arguments},ident=number)
        assert repeated==response,'MCP retry repeated an effect or changed its retained result'
        if tool=='boxen_continuity' and arguments.get('action')=='write':
            conflict=mcp_call('tools/call',{'name':tool,'arguments':{**arguments,'memory':'conflicting retry'}},ident=number)
            assert 'error' in conflict,'conflicting MCP ID reuse was accepted'
        result=response['result'];value=json.loads(result['content'][0]['text'])
        return {'success':not result.get('isError',False),'contentItems':[{'type':'inputText','text':json.dumps(value)}]},value
    request_id = "tool-"+str(number)
    item_id = "tool-item-"+str(number)
    notification("item/started", {"item":{"id":item_id,"type":"dynamicToolCall","tool":tool,"arguments":arguments,"status":"inProgress"}})
    emit({"id":request_id,"method":"item/tool/call","params":{"threadId":thread,"turnId":"fixture-turn","callId":item_id,"tool":tool,"arguments":arguments}})
    with response_ready:
        assert response_ready.wait_for(lambda:request_id in responses,timeout=10), "resident tool was not answered by daemon"
        response = responses.pop(request_id)
    notification("item/completed", {"item":{"id":item_id,"type":"dynamicToolCall","tool":tool,"status":"completed","contentItems":response["contentItems"],"success":response["success"]}})
    if discard_receipt:
        return None
    return response, json.loads(response["contentItems"][0]["text"])


def continuity(arguments,number):
    return invoke("boxen_continuity",arguments,number)


def emit(message):
    with lock:
        print(json.dumps(message), flush=True)


def notification(method, params):
    emit({"method": method, "params": {"threadId": thread, "turnId": "fixture-turn", **params}})


def work(prompt):
    notification("turn/started", {"turn": {"id": "fixture-turn"}})
    notification("item/started", {"item": {"id": "thought", "type": "reasoning", "summary": []}})
    notification("item/reasoning/summaryTextDelta", {"itemId": "thought", "delta": "Checking the remote workspace."})
    notification("item/started", {"item": {"id": "command", "type": "commandExecution", "command": "fixture command", "status": "inProgress"}})
    if prompt == 'New request after import':
        def conversation(args, call_id):
            return mcp_call('tools/call', {'name':'boxen_conversation','arguments':args}, ident=call_id)['result']
        def page(args, call_id):
            response = conversation(args, call_id)
            assert not response['isError'], response
            return json.loads(response['content'][0]['text'])
        first = page({'limit':1}, 2000)
        original = first['messages'][0]
        assert original['role'] == 'user' and original['text'] == 'Original source question'
        assert original['timestamp_ms'] == 1600000000000
        second = page({'cursor':first['next_cursor'], 'limit':1}, 2001)
        assert second['messages'][0]['text'] == 'Native historical answer 🐈'
        search = page({'query':'historical answer'}, 2002)
        assert search['messages'][0]['text'] == 'historical answer 🐈' and search['match']['byte'] == 7
        assert conversation({'thread_id':'f'*64}, 2003)['isError']
        assert conversation({'cursor':'f'*64 + ':1:0'}, 2004)['isError']
    if prompt.startswith('CAMPFIRE_GUEST:'):
        args = json.loads(prompt.split(':', 1)[1])
        reply = mcp_call('tools/call', {'name':'boxen_campfire','arguments':args})['result']
        assert reply['isError'] == (args['action'] == 'set_enabled')
    if prompt == "SLOW desktop transport proof":
        notification("thread/tokenUsage/updated", {"tokenUsage": {
            "last": {"totalTokens": 88}, "total": {"totalTokens": 880},
            "modelContextWindow": 100}})
    notification("item/commandExecution/outputDelta", {"itemId": "command", "delta": "first output\n"})
    if prompt == "GRID_INSPECTOR_RECEIPT":
        notification("thread/tokenUsage/updated", {"tokenUsage": {
            "last": {"totalTokens": 61400, "inputTokens": 61000, "outputTokens": 400},
            "total": {"totalTokens": 61400}, "modelContextWindow": 100000}})
        notification("item/completed", {"item": {"id": "tests", "type": "commandExecution",
                     "command": "dotnet test", "status": "failed", "exitCode": 1,
                     "aggregatedOutput": "Failed! - Failed: 2, Passed: 244, Skipped: 0, Total: 246"}})
    if prompt == "NO_CONVENTIONAL_RESPONSE":
        notification("item/completed", {"item": {"id": "command", "type": "commandExecution",
                     "command": "fixture command", "status": "completed", "aggregatedOutput": "fixture output"}})
        notification("turn/completed", {"turn": {"id": "fixture-turn", "status": "completed"}})
        return
    if prompt in ("LATE_TOOL", "LATE_TOOL_EOF"):
        notification("turn/completed", {"turn": {"id": "fixture-turn", "status": "completed"}})
        if prompt == "LATE_TOOL_EOF":
            os._exit(0)
        notification("item/completed", {"turnId": "old-fixture-turn",
                     "item": {"id": "command", "type": "commandExecution", "status": "completed"}})
        deadline = time.monotonic() + 12
        while not pathlib.Path("release-late-fixture").exists():
            assert time.monotonic() < deadline, "fixture was never released"
            time.sleep(.02)
        notification("item/commandExecution/outputDelta", {"itemId": "command", "delta": "late command output\n"})
        notification("item/completed", {"item": {"id": "answer", "type": "agentMessage",
                     "text": "Late work completed."}})
        notification("item/completed", {"item": {"id": "command", "type": "commandExecution",
                   "command": "fixture command", "status": "completed", "aggregatedOutput": "late command output"}})
        return

    if prompt.startswith("TOOL_APPROVALS:"):
        for index, case in enumerate(json.loads(prompt.split(":", 1)[1])):
            request_id = 0 if index == 0 else f"tool-permission-{index}"
            emit({"id": request_id, "method": "mcpServer/elicitation/request", "params": {
                "threadId": thread, "turnId": "fixture-turn", "serverName": "cua_repl",
                "message": "Allow the fixture tool?", "mode": "form",
                "requestedSchema": {"type": "object", "properties": {}},
                "_meta": {"codex_approval_kind": case.get("kind", "mcp_tool_call"),
                          "connector_id": case["connector"], "tool_name": "fixture_action"}}})
            with response_ready:
                assert response_ready.wait_for(lambda: request_id in responses, timeout=25), "permission was not answered"
                result = responses.pop(request_id)
            action = case.get("action", "accept")
            assert result == {"action": action, "content": {} if action == "accept" else None}, result
            notification("serverRequest/resolved", {"requestId": request_id})
    if prompt.startswith("ELICITATION_"):
        expected = prompt.removeprefix("ELICITATION_").lower()
        emit({"id": 0, "method": "mcpServer/elicitation/request", "params": {
            "threadId": thread, "turnId": "fixture-turn", "serverName": "fixture",
            "message": "Allow Computer Use to use Example App?", "mode": "form",
            "requestedSchema": {"type": "object", "properties": {}},
            "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "get_app_state",
                      "tool_params_display": [{"display_name": "App", "value": "Example App"}]}}})
        with response_ready:
            assert response_ready.wait_for(lambda: 0 in responses, timeout=20), "elicitation was not answered"
            result = responses.pop(0)
        assert result == {"action": expected, "content": {} if expected == "accept" else None}, result
        notification("serverRequest/resolved", {"requestId": 0})
    if prompt == "ATTRIBUTED_GATE_FIXTURE":
        emit({"id": 0, "method": "item/commandExecution/requestApproval", "params": {
            "threadId": thread, "turnId": "fixture-turn", "itemId": "command",
            "command": "echo fixture", "availableDecisions": ["accept", "decline"]}})
        with response_ready:
            assert response_ready.wait_for(lambda: 0 in responses, timeout=20), "fixture approval was not answered"
            assert responses.pop(0) == {"decision": "decline"}
        notification("serverRequest/resolved", {"requestId": 0})
        time.sleep(0.8)
    if prompt == "LONG_COMMAND_REVIEW":
        emit({"id": 0, "method": "item/commandExecution/requestApproval", "params": {
            "threadId": thread, "turnId": "fixture-turn", "itemId": "command",
            "command": "echo sample output\n" * 200,
            "availableDecisions": ["accept", {"acceptWithExecpolicyAmendment": {
                "execpolicy_amendment": ["echo"]}}, "cancel"]}})
        with response_ready:
            assert response_ready.wait_for(lambda: 0 in responses, timeout=20), "command was not answered"
            result = responses.pop(0)
        assert result == {"decision": "accept"}, result
        notification("serverRequest/resolved", {"requestId": 0})
    if "APPROVAL" in prompt and not prompt.startswith("TOOL_APPROVALS:"):
        emit({"id": "approval-1", "method": "item/commandExecution/requestApproval", "params": {"threadId": thread, "turnId": "fixture-turn", "command": "fixture command", "itemId": "command"}})
        while not approved.wait(0.02) and not cancel.is_set():
            pass
        notification("serverRequest/resolved", {"requestId": "approval-1"})
    answer = "Fixture result"
    if prompt.startswith("WORK_INTERFACE:"):
        values = {}
        counter = 10000
        def resolve_refs(value):
            if isinstance(value, dict) and set(value)=={'$ref'}:
                parts=value['$ref'].split('.')
                found=values[parts[0]]
                for part in parts[1:]:found=found[int(part)] if isinstance(found,list) else found[part]
                return found
            if isinstance(value,dict):return {k:resolve_refs(v) for k,v in value.items()}
            if isinstance(value,list):return [resolve_refs(v) for v in value]
            return value
        for step in json.loads(prompt.split(':',1)[1]):
            args=resolve_refs(step['args'])
            for attempt in range(100):
                counter+=1
                response,value=invoke(step['tool'],args,counter,dynamic=step.get('dynamic',False))
                assert response['success'] != step.get('error',False) or step.get('allow_error',False),(step,value)
                if step.get('until_request'):
                    pending=[e for e in value.get('events',[]) if 'request_id' in e]
                    if pending:value['backend_request_id']=pending[-1]['request_id'];break
                elif not step.get('until_done') or value.get('done'):break
                args['after']=value['next_after'];args['wait_ms']=20000
            else:raise AssertionError('work did not finish')
            for path,expected in step.get('expect',{}).items():
                found=value
                for part in path.split('.'):found=found[int(part)] if isinstance(found,list) else found[part]
                assert found==resolve_refs(expected),(path,found,expected,value)
            if step.get('save'):values[step['save']]=value
        pathlib.Path('work-interface-results.json').write_text(json.dumps(values))
        answer='WORK_INTERFACE_COMPLETE'
    if prompt == 'WORK_LONG':
        answer='🐈'*50000
    if prompt == 'WORK_CHILD':
        pathlib.Path('evidence.txt').write_text('retained remote evidence 🐈')
        answer='WORK_CHILD_COMPLETE'
    if prompt.startswith("EXECUTION_HISTORY_PROOF:"):
        retained = pathlib.Path.cwd().parent.parent / "attachments" / prompt.split(":", 1)[1]
        assert retained.read_bytes() == b"fixture Codex attachment execution-proof"
        answer = "historical attachment readable"
    if prompt == "EXECUTION_PROOF":
        effect = pathlib.Path("execution-proof.json")
        observed = {"account": os.environ.get("USER") or os.environ.get("USERNAME"),
                    "uid": os.geteuid() if hasattr(os, "geteuid") else None,
                    "home": str(pathlib.Path.home()), "cwd": str(pathlib.Path.cwd())}
        if sys.platform == "darwin":
            import subprocess
            observed["session"] = subprocess.check_output(["/bin/launchctl", "managername"], text=True).strip()
        effect.write_text(json.dumps(observed), encoding="utf-8")
        answer = json.dumps(observed)
    if prompt == "WORKSPACE_MOVE_FIXTURE":
        response, history = invoke("boxen_thread_files", {"action":"list"}, 100)
        assert response["success"] and len(history["directories"]) == 2
        prior = history["directories"][1]
        attachment = prior["attachments"][0]
        response, retained = invoke("boxen_thread_files", {"action":"attachment","run_id":prior["run_id"],"digest":attachment["digest"]}, 102)
        assert response["success"] and pathlib.Path(retained["path"]).stat().st_size == attachment["size"]
        response, file = invoke("boxen_thread_files", {"action":"pull","run_id":prior["run_id"],"path":"earlier.bin"}, 101)
        assert response["success"], file
        assert pathlib.Path(file["path"]).read_bytes() == b"source changed after its original snapshot"
        answer = file["file"]["digest"]
    if prompt.startswith('EVENT_GAME:'):
        settings=json.loads(prompt.split(':',1)[1]);sub=settings['subscription_id'];generation=settings['source_generation']
        response,listed=invoke('boxen_observations',{'action':'list'},190);assert response['success'] and any(s['spec']['id']==sub for s in listed['subscriptions'])
        response,batch=invoke('boxen_observations',{'action':'read','id':sub},191);assert response['success']
        response,look=invoke('boxen_adapter',{'subscription_id':sub,'source_generation':generation,'tool':'look','arguments':{}},192)
        assert response['success'] and not look.get('unknown'),look
        revision=look['response']['observations'][0]['payload']['revision']
        for number,direction in enumerate(['east','east','south','south']):
            response,result=invoke('boxen_adapter',{'subscription_id':sub,'source_generation':generation,'tool':'move','arguments':{'direction':direction,'revision':revision}},193+number)
            assert response['success'] and result['response']['result']['accepted'],result
            revision=result['response']['observations'][0]['payload']['revision']
        assert result['response']['observations'][0]['payload']['won']
        response,stale=invoke('boxen_adapter',{'subscription_id':sub,'source_generation':generation,'tool':'move','arguments':{'direction':'north','revision':1}},198)
        assert response['success'] and not stale['response']['result']['accepted']
        answer='EXTERNAL_GAME_WON'
    if prompt.startswith('EVENT_CALL:'):
        response,result=invoke('boxen_adapter',json.loads(prompt.split(':',1)[1]),199)
        assert response['success'];answer=json.dumps(result)
    if "RESIDENT_ACCESS" in prompt:
        assert not invoke('boxen_thread_request',{},174,dynamic=True)[0]['success']
        assert not invoke('boxen_continuity',{'action':'write','memory_file':'private'},175)[0]['success']
    if "RESIDENT_" in prompt:
        assert resident_context is not None
        response, state = continuity({"action":"read"}, 1)
        assert response["success"] and state["id"] == resident_context["id"]
        if "RESIDENT_WRITE" in prompt:
            response, state = continuity({"action":"write","expected_revision":state["revision"],"memory":"fixture durable memory"},2)
            assert response["success"]
        elif "RESIDENT_QUOTA" in prompt:
            response, result = continuity({"action":"write","expected_revision":state["revision"],"memory":"x"*300000},2)
            assert not response["success"] and "quota exceeded" in result["error"]
        elif "RESIDENT_STALE" in prompt:
            response, result = continuity({"action":"write","expected_revision":state["revision"]-1,"memory":"stale overwrite"},2)
            assert not response["success"] and "revision conflict" in result["error"]
        answer = json.dumps(state)
    if resident_context is not None and prompt.startswith(("Mailbox activation.","Message activation.")):
        activation = json.loads(prompt.rsplit("\n",1)[1])
        response, inbox = invoke("boxen_mailbox",{},10)
        assert response["success"] and len(inbox["messages"]) >= len(activation["messages"])
        for incoming in activation["messages"]:
            assert any(m["id"]==incoming["id"] and m["delivery"]=="presented" for m in inbox["messages"])
        for incoming in activation["messages"]:
            if incoming['body'].startswith('MESSAGING:'):
                response,available=invoke('boxen_messages',{'action':'list'},250)
                assert response['success']
                response,page=invoke('boxen_messages',{'action':'inbox'},251)
                assert response['success'] and any(m['id']==incoming['id'] for m in page['messages'])
                response,result=invoke('boxen_messages',json.loads(incoming['body'].split(':',1)[1]),252)
                answer=json.dumps({'success':response['success'],'result':result})
        if activation["directions"].startswith("CAMPFIRE:"):
            args = json.loads(activation["directions"].split(":", 1)[1])
            response, result = invoke("boxen_campfire", args, 300, dynamic=args["action"] == "join")
            answer = json.dumps({"success": response["success"], "result": result})
        eligible = [m for m in activation["messages"] if m["body"].startswith("REPLY")]
        if eligible:
            incoming=eligible[0]
            send={"id":secrets.token_hex(32),"to":incoming["reply_to"],"subject":"Re: "+incoming["subject"],"body":"DELIVERED_EXPLICIT_REPLY","in_reply_to":incoming["id"]}
            response, sent=invoke("boxen_send_message",send,11)
            assert response["success"]
            response, retried=invoke("boxen_send_message",send,12)
            assert response["success"] and retried["id"]==sent["id"]
        for incoming in activation["messages"]:
            if incoming["body"] != "RECOVER_REPLY":
                continue
            lookup = {"action": "status", "in_reply_to": incoming["id"]}
            file = pathlib.Path("review-fixture.md")
            reply = {"to": incoming["reply_to"], "subject": "Original reply",
                     "body": "Original draft", "in_reply_to": incoming["id"],
                     "attachments": [str(file)]}
            response, _ = invoke("boxen_send_message", reply, 267, dynamic=True)
            assert not response["success"]
            response, _ = invoke("boxen_messages", lookup, 260, dynamic=True)
            assert not response["success"]
            file.write_bytes(b"# Resident attachment\nOriginal bytes.\n")
            invoke("boxen_send_message", reply, 261, dynamic=True, discard_receipt=True)
            file.unlink()
            response, recovered = invoke("boxen_messages", lookup, 262, dynamic=True)
            assert response["success"] and recovered["body"] == reply["body"]
            response, retry = invoke("boxen_send_message", reply, 263, dynamic=True)
            assert response["success"] and retry["id"] == recovered["id"]
            assert retry["attachments"] == recovered["attachments"]
            response, conflict = invoke("boxen_send_message", {**reply, "attachments": ["other.md"]}, 266, dynamic=True)
            assert not response["success"] and "different attachment input" in conflict["error"]
            assert retry["status"] == retry["delivery"]["status"]
            assert retry["status"] in ("queued", "accepted")
            response, conflict = invoke("boxen_send_message", {**reply, "body": "Rewritten draft"}, 264, dynamic=True)
            assert not response["success"] and "different input" in conflict["error"]
            follow_up = {**reply, "id": secrets.token_hex(32), "body": "Intentional follow-up", "attachments": []}
            response, sent = invoke("boxen_send_message", follow_up, 265, dynamic=True)
            assert response["success"] and sent["id"] == follow_up["id"]
        relays=[m for m in activation["messages"] if m["body"].startswith("RELAY:")]
        if relays:
            response,result=invoke("boxen_send_message",{"to":{"type":"resident","id":relays[0]["body"].split(":",1)[1]},"subject":"Resident relay","body":"SILENT resident relay"},14)
            assert response["success"]
        if "MAIL_BAD_SEND" in prompt:
            response,result=invoke("boxen_send_message",{"to":{"type":"resident","id":resident_context["id"]},"subject":"","body":"invalid"},13)
            assert not response["success"] and "subject" in result["error"]
        if "MAIL_THREAD" in prompt:
            request_id=secrets.token_hex(32)
            response,worker=invoke("boxen_thread_request",{"request_id":request_id,"prompt":"ordinary worker"},20)
            assert response["success"] and "resident_id" not in worker["record"]["spec"]
            for attempt in range(100):
                response,result=invoke("boxen_thread_result",{"request_id":request_id},21+attempt)
                assert response["success"]
                if result["done"]:break
                time.sleep(.05)
            assert result["response"]=="Fixture result"
        if "SCHEDULE_SELF" in activation['directions']:
            create = {"action":"create","spec":{"id":secrets.token_hex(32),"name":"Resident-owned future activation","directions":"Authored by the resident fixture","at_ms":int(time.time()*1000)+86400000}}
            response,job=invoke("boxen_schedule",create,180)
            assert response["success"] and job["definition"]["target"]=={"type":"resident","id":resident_context["id"]}
            response,retried=invoke("boxen_schedule",create,182)
            assert response["success"] and retried==job
        if activation['directions'].startswith('SCHEDULE_SCOPE:'):
            response,result=invoke("boxen_schedule",{"action":"get","id":activation['directions'].split(':',1)[1]},181)
            assert not response['success'] and 'only the attached resident' in result['error']
        if not "RESIDENT_" in prompt: answer = "PRIVATE_NARRATION_ONLY"
    for number in range(30 if "SLOW" in prompt else 5):
        if cancel.wait(0.1):
            break
        notification("item/commandExecution/outputDelta", {"itemId": "command", "delta": f"tick {number}\n"})
    if prompt == "SLOW desktop transport proof":
        compaction = {"item": {"id": "fixture-compaction", "type": "contextCompaction"}}
        notification("item/started", compaction)
        notification("item/completed", compaction)
        notification("thread/tokenUsage/updated", {"tokenUsage": {
            "last": {"totalTokens": 22}, "total": {"totalTokens": 902},
            "modelContextWindow": 100}})
    if "LARGE" in prompt:
        notification("item/commandExecution/outputDelta", {"itemId": "command", "delta": "🐈" * 50000})
    status = "interrupted" if cancel.is_set() else "completed"
    notification("item/completed", {"item": {"id": "command", "type": "commandExecution", "command": "fixture command", "status": status, "aggregatedOutput": "fixture output"}})
    notification("item/started", {"item": {"id": "answer", "type": "agentMessage", "text": ""}})
    notification("item/agentMessage/delta", {"itemId": "answer", "delta": answer})
    notification("item/completed", {"item": {"id": "answer", "type": "agentMessage", "text": answer}})
    notification("turn/completed", {"turn": {"id": "fixture-turn", "status": status, "error": None}})


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if import_root:
        # Concurrent read-only captures must not share a Windows append cursor.
        with (import_root / f'requests-{os.getpid()}.jsonl').open('a', encoding='utf-8') as log:
            log.write(json.dumps(request)+'\n')
    if method is None:
        if request.get("id") == "approval-1": approved.set()
        else:
            with response_ready:
                responses[request["id"]] = request["result"]
                response_ready.notify_all()
        continue
    if method == "initialized":
        continue
    if method == "initialize":
        mode_path = pathlib.Path("boxen-fixture-initialize")
        if mode_path.is_file():
            mode = mode_path.read_text().strip()
            if mode == "timeout":
                continue
            if mode == "delay":
                time.sleep(.2)
        result = {"userAgent": "fixture"}
    elif method == "model/list":
        assert request["params"].get("includeHidden") is False
        machine = os.environ.get("BOXEN_FIXTURE_MODEL_MACHINE", "fixture")
        cursor = request["params"].get("cursor")
        if cursor is None:
            result = {"data": [
                {"id": f"{machine}-picker-id", "model": f"{machine}-primary", "displayName": f"{machine.title()} Primary",
                 "isDefault": True, "defaultReasoningEffort": "medium",
                 "supportedReasoningEfforts": [{"reasoningEffort": "medium"}, {"reasoningEffort": "ultra"}]},
                {"model": "hidden-fixture", "hidden": True},
            ], "nextCursor": "more-models"}
        else:
            assert cursor == "more-models"
            result = {"data": [{"model": f"{machine}-secondary", "displayName": f"{machine.title()} Secondary",
                                "supportedReasoningEfforts": [{"reasoningEffort": "persistent",
                                                               "description": "Long-running work"}]}], "nextCursor": None}
    elif method == "thread/read" and import_root:
        assert request['params'].get('includeTurns') is False
        if request['params']['threadId'] != native_import_id:
            emit({'id':request['id'],'error':{'code':-32602,'message':'fixture native thread missing'}})
            continue
        result = {'thread':{'id':thread,'cwd':str(import_root),'model':'fixture','modelProvider':'fixture-provider','name':'Imported fixture','preview':'Old source prompt','turns':[],'status':{'type':'notLoaded'}}}
        if (import_root/'fixture-mismatch-id').exists():result['thread']['id']='wrong-native-thread'
    elif method == "thread/turns/list" and import_root:
        assert request['params']['threadId']==native_import_id and request['params']['itemsView']=='full'
        assert request['params']['sortDirection']=='asc'
        cursor=request['params'].get('cursor')
        result={'data':[{'id':'old-turn-1' if cursor is None else 'old-turn-2','startedAt':1600000000,'status':'completed','items':[{'type':'userMessage','id':'old-user-'+str(cursor),'content':[{'type':'text','text':'Original source question'}]},{'type':'commandExecution','id':'old-tool-'+str(cursor),'command':'historical tool, not executed by import','aggregatedOutput':'Original source output','status':'completed'},{'type':'agentMessage','id':'old-answer-'+str(cursor),'text':'Native historical answer 🐈'}]}],'nextCursor':'page-two' if cursor is None else None}
        if (import_root/'fixture-in-progress').exists():result['data'][0]['status']='inProgress'
        if (import_root/'fixture-partial-items').exists():result['data'][0]['itemsView']='summary'
        if (import_root/'fixture-repeat-cursor').exists():result['data'][0]['id']='old-turn-'+str(len(list(import_root.glob('cursor-*'))));(import_root/('cursor-'+secrets.token_hex(4))).touch();result['nextCursor']='page-two'
        if (import_root/'fixture-large-item').exists():result['data'][0]['items'][0]['content'][0]['text']='x'*(4*1024*1024)
        if (import_root/'fixture-changing-source').exists():
            # A metadata recheck sees a different cwd after the first page.
            (import_root/'fixture-mismatch-id').touch()
    elif method in ["thread/start", "thread/resume"]:
        restricted=request['params'].get('sandbox')=='workspace-write'
        if restricted:
            promoted_bridge=request['params']['config']['mcp_servers.boxen_resident']
            names={t['name'] for t in mcp_call('tools/list')['result']['tools']}
            assert names=={'boxen_mailbox','boxen_continuity'},names
            assert not invoke('boxen_work',{'action':'list'},173)[0]['success']
        elif 'mcp_servers.boxen_resident' in request['params'].get('config',{}):
            assert method=='thread/resume'
            assert 'developerInstructions' not in request['params']
            promoted_bridge=request['params']['config']['mcp_servers.boxen_resident']
            assert promoted_bridge['default_tools_approval_mode']=='approve' and not promoted_bridge.get('tools'), 'all resident bridge tools use server-wide approval'
            bridge_rejection_checks()
            try:
                urllib.request.urlopen(urllib.request.Request(promoted_bridge['url'],data=b'{"jsonrpc":"2.0","id":1,"method":"tools/list"}',headers={'Content-Type':'application/json'}),timeout=2)
                raise AssertionError('bridge accepted an unauthenticated client')
            except urllib.error.HTTPError as error:
                assert error.code==401,error.code
            initialized=mcp_call('initialize',{'protocolVersion':'2025-03-26','capabilities':{},'clientInfo':{'name':'fixture','version':'1'}})
            assert initialized['result']['capabilities']['tools']
        if 'mcp_servers.boxen_work' in request['params'].get('config',{}):
            work_bridge=request['params']['config']['mcp_servers.boxen_work']
            assert work_bridge['default_tools_approval_mode']=='approve'
            denied=mcp_call('tools/call',{'name':'boxen_continuity','arguments':{'action':'read'}},ident=9998)
            assert denied['result']['isError'], 'anonymous bridge exposed identity tools'
        if import_root:
            assert method=='thread/resume', 'imported native thread was silently replaced'
            assert request['params']['threadId']==native_import_id
            assert request['params']['modelProvider']=='fixture-provider'
            assert 'developerInstructions' not in request['params'], 'import overwrote native instructions'
        if not restricted:
            assert request["params"]["sandbox"] == "danger-full-access"
            assert request["params"]["approvalPolicy"] == "on-request"
        missing=pathlib.Path(request["params"]["cwd"])/"fixture-forget-session"
        if method=="thread/resume" and missing.exists():
            missing.unlink()
            emit({"id":request["id"],"error":{"code":-32000,"message":"fixture backend session missing"}})
            continue
        if "developerInstructions" in request["params"] and "Saved continuity snapshot at turn acceptance (JSON):" in request["params"]["developerInstructions"]:
            resident_context = json.loads(request["params"]["developerInstructions"].split("Saved continuity snapshot at turn acceptance (JSON):\n",1)[1].split("\n",1)[0])
            assert resident_context["machine_id"] in request["params"]["developerInstructions"]
            assert resident_context["environment"]["os"] == {"darwin":"macos","win32":"windows"}.get(sys.platform,sys.platform)
            if method == "thread/start": assert request["params"]["dynamicTools"][0]["name"] == "boxen_continuity"
            if "The previous backend session could not be resumed." in request["params"]["developerInstructions"]:
                assert "retained_runs_directory" in request["params"]["developerInstructions"]
                assert "total_prior_events" in request["params"]["developerInstructions"]
                assert "RESIDENT_" in request["params"]["developerInstructions"]
        session_method = method
        session_params = request["params"]
        result = {"thread": {"id": thread}, "model": session_params.get("model", "fixture")}
        if restricted:
            result.update(sandbox=dict(type='workspaceWrite',networkAccess=False),approvalPolicy=session_params['approvalPolicy'],approvalsReviewer=session_params['approvalsReviewer'])
            if (pathlib.Path(session_params['cwd'])/'fixture-mismatch-access').exists():
                result['sandbox']['type']='dangerFullAccess'
        if method == 'thread/resume' and (pathlib.Path(request['params']['cwd'])/'fixture-large-resume').exists():
            if not request['params'].get('excludeTurns', False):
                result['thread']['turns'] = [{'id':'historical-large-turn','text':'x'*(4*1024*1024)}]
    elif method == "config/read":
        result = {"config": {"model_reasoning_effort": "medium"}}
    elif method == "turn/start":
        params = request["params"]
        prompt = params["input"][-1]["text"]
        assert params["input"][0]["text"].endswith('\n\n--- Activation from Boxen ---\n' if prompt.startswith('Message activation') else '\n\n--- Message from the request author ---\n')
        if prompt == "TERMINAL_BEFORE_START_ACK":
            notification("turn/started", {"turn": {"id": "fixture-turn"}})
            notification("item/agentMessage/delta", {"itemId": "answer", "delta": "Early response."})
            notification("item/completed", {"item": {"id": "answer", "type": "agentMessage",
                         "text": "Early response."}})
            notification("turn/completed", {"turn": {"id": "fixture-turn", "status": "completed"}})
            continue
        direction = (json.loads(prompt.split("\n", 1)[1])["directions"]
                     if prompt.startswith("Message activation.") else prompt)
        if direction == "Authored by the resident fixture":
            context = params["input"][0]["text"]
            assert '"handoff"' in context and '"run_id"' in context and '"call_id"' in context
        if direction.startswith("EXPECT_EFFORT:"):
            effort = direction.split(":", 1)[1]
            expected = "medium" if effort == "default" else effort
            assert params.get("effort") == expected, params
            configured = session_params.get("config", {}).get("model_reasoning_effort")
            assert configured == (None if effort == "default" else expected), configured
        if request["params"]["input"][-1]["text"] == "WORKSPACE_MOVE_FIXTURE":
            assert params["effort"] == "high"
            assert session_method == "thread/start"
            assert any(tool["name"]=="boxen_thread_files" for tool in session_params["dynamicTools"])
            assert "First thought" in session_params["developerInstructions"]
            assert "changed this conversation's execution settings" in request["params"]["input"][0]["text"]
        if request["params"]["input"][-1]["text"] == "WORKSPACE_SETTINGS_FIXTURE":
            assert session_method == "thread/resume"
            assert session_params["model"] == "fixture-second-model"
            assert pathlib.Path.cwd().samefile(pathlib.Path(session_params["cwd"]))
            metadata = request["params"]["input"][0]["text"]
            assert "changed this conversation's execution settings" in metadata
            change, _ = json.JSONDecoder().raw_decode(
                metadata.split("This metadata is supplied by Boxen. ", 1)[1])
            assert change["current"]["cwd"] == session_params["cwd"]
        if request["params"]["input"][-1]["text"] == "SLOW ATTACHMENT_FIXTURE":
            assert all(item["type"] == "text" for item in request["params"]["input"])
            metadata = request["params"]["input"][0]["text"]
            assert "fixture Codex attachment " not in metadata
            files, _ = json.JSONDecoder().raw_decode(metadata.rsplit("are not included in this input. ", 1)[1])
            assert len(files) == 1 and files[0]["name"] == "managed.txt"
            assert pathlib.Path(files[0]["path"]).read_bytes().startswith(b"fixture Codex attachment ")
        if promoted_bridge and not restricted:
            context=request['params']['input'][0]['text']
            resident_context=json.loads(context.split('Saved continuity snapshot at turn acceptance (JSON):\n',1)[1].split('\n',1)[0])
            denied=mcp_call('tools/call',{'name':'boxen_continuity','arguments':{'action':'read','resident_id':'f'*64}},ident=9999)
            assert denied['result']['isError'],'bridge let a caller select another resident'
        result = {"turn": {"id": "fixture-turn", "status": "inProgress"}}
        emit({"id": request["id"], "result": result})
        threading.Thread(target=work, args=(request["params"]["input"][-1]["text"],), daemon=True).start()
        continue
    elif method == "turn/interrupt":
        cancel.set()
        result = {}
    elif method == "turn/steer":
        parts = request["params"]["input"]
        if len(parts) == 1 and parts[0]["text"].startswith("\nBoxen attachment metadata"):
            assert parts[0]["type"] == "text"
            files = json.loads(parts[0]["text"].rsplit("are not included in this input. ", 1)[1])
            assert pathlib.Path(files[0]["path"]).read_bytes().startswith(b"fixture Codex attachment ")
        result = {"turnId": "fixture-turn"}
    elif method == 'mcpServerStatus/list' and (promoted_bridge or work_bridge):
        listed=mcp_call('tools/list')['result']['tools']
        result={'data':[{'name':'boxen_resident' if promoted_bridge else 'boxen_work','tools':{t['name']:t for t in listed}}]}
    else:
        raise AssertionError(method)
    emit({"id": request["id"], "result": result})
