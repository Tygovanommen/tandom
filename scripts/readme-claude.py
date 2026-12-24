#!/usr/bin/env python3
"""The stand-in for the Claude Code CLI that scripts/readme-shots.py records: like
scripts/fake-claude.sh, but it really edits the demo's files, so the changes and the diff are real."""
import json, os, sys, time

root = os.getcwd()
MODEL = "claude-opus-5-6"
count = 0


def out(**event):
    print(json.dumps(event), flush=True)


def say(text):
    words = text.split(" ")
    for ix, word in enumerate(words):
        delta = word + (" " if ix < len(words) - 1 else "")
        out(type="stream_event", session_id="demo", parent_tool_use_id=None,
            event={"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": delta}})
        time.sleep(0.045)
    out(type="assistant", parent_tool_use_id=None, message={"role": "assistant", "content": [{"type": "text", "text": text}]})


def tool(name, seconds=0.5, result="ok", **given):
    global count
    count += 1
    out(type="assistant", parent_tool_use_id=None,
        message={"role": "assistant", "content": [{"type": "tool_use", "id": f"t{count}", "name": name, "input": given}]})
    time.sleep(seconds)
    out(type="user", parent_tool_use_id=None,
        message={"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"t{count}", "is_error": False, "content": result}]})


def edit(path, old, new):
    path = os.path.join(root, path)
    with open(path) as file:
        text = file.read()
    assert old in text, f"{old!r} is not in {path}"
    with open(path, "w") as file:
        file.write(text.replace(old, new, 1))
    tool("Edit", file_path=path, old_string=old, new_string=new)


def remember_me():
    say("I'll add the option to the API in **backend**, then the checkbox in **frontend**.")
    edit("backend/app/Http/Requests/LoginRequest.php", "'password' => 'required|string'",
         "'password' => 'required|string', 'remember' => 'boolean'")
    edit("backend/app/Http/Controllers/LoginController.php",
         "        return response()->json(['token' => $user->createToken('web')->plainTextToken]);",
         "        $expires = $request->boolean('remember') ? now()->addDays(30) : now()->addHours(8);\n"
         "        $token = $user->createToken('web', ['*'], $expires);\n\n"
         "        return response()->json(['token' => $token->plainTextToken]);")
    edit("frontend/pages/login.vue", "const password = ref('')\n", "const password = ref('')\nconst remember = ref(false)\n")
    edit("frontend/pages/login.vue", "login(email, password)", "login(email, password, remember)")
    edit("frontend/pages/login.vue", '    <button type="submit">',
         '    <label><input v-model="remember" type="checkbox"> Remember me</label>\n    <button type="submit">')
    tool("Bash", 0.9, "Tests: 6 passed", command="php artisan test --filter=LoginTest", description="Run the login tests")
    say("Done. With **Remember me** ticked the token lasts 30 days, otherwise 8 hours. The login tests pass.")


def profile():
    say("I'll start with the profile endpoint, then the page that shows it.")
    tool("Read", 0.3, file_path=f"{root}/backend/routes/api.php")
    # still running when the recording ends (it takes about 25 s)
    tool("Bash", 60, command="npm run test:e2e", description="Run the browser tests")


for line in sys.stdin:
    message = json.loads(line)
    if message.get("type") == "control_request":
        response = {}
        if message.get("request", {}).get("subtype") == "initialize":
            response = {"commands": [], "agents": [], "models": [{"value": "default", "resolvedModel": MODEL, "displayName": "Opus 5.6"}]}
        out(type="control_response", response={"subtype": "success", "request_id": message.get("request_id"), "response": response})
    elif message.get("type") == "user":
        out(type="system", subtype="init", session_id=f"demo-{os.getpid()}", tools=["Read"], model=MODEL)
        now = int(time.time())
        window = lambda used, left: {"utilization": used, "resetsAt": now + left, "status": "allowed"}
        out(type="rate_limit_event", session_id="demo", rate_limit_info={
            "status": "allowed", "unifiedWindows": {"five_hour": window(0.42, 8100), "seven_day": window(0.18, 280000)}})
        profile() if "profile" in line.lower() else remember_me()
        out(type="result", subtype="success", is_error=False, result="ok", total_cost_usd=0.01,
            modelUsage={MODEL: {"contextWindow": 1000000}})
