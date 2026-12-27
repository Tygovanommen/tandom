#!/usr/bin/env bash
# A stand-in for the Claude Code CLI, for the Claude panel demo and for driving the UI by script.
# It reads stream-json lines on stdin and prints canned stream-json events with small delays.
# Point the app at it with WS_CLAUDE_CLI=scripts/fake-claude.sh (see crates/app/src/bin/claude_demo.rs).
#
# The prompt text picks the scenario:
#   ...error...   the turn fails ("Not logged in"), as a result with is_error
#   ...hitlimit... the turn fails on the 5-hour limit, which resets FAKE_CLAUDE_RESET_IN seconds
#                 (default 8100) from now
#   ...crash...   the process writes to stderr and exits
#   ...long...    streams text for about a minute; stop it with the Stop button
#   ...deny...    a Bash call that is denied (permission_denials in the result)
#   ...ask...     a Bash call that asks first (can_use_tool control_request); waits for the real
#                 control_response (allow or deny) before finishing the turn
#   ...fail...    a tool call whose result is an error
#   ...outputs... calls with a long command, long output, a subagent's prompt and report, and a
#                 failure: for the details that open under a tool row
#   ...slow...    like the default, but waits 4 s first (a turn long enough to count seconds)
#   ...devserver... a Bash call that starts Vite (its output announces http://localhost:5173/),
#                 then an answer with a link to https://vite.dev
#   ...subagent... two subagents (Task and Agent calls) that run for FAKE_CLAUDE_AGENT_SECONDS (default 6),
#                 with the CLI's task lines; the second runs in the background and ends that
#                 long after the turn did, with a call of its own that is still running when the
#                 turn ends. For the subagents card and the status bar's dropdown
#   ...bgcommand... a Bash call with run_in_background (a build) that ends
#                 FAKE_CLAUDE_COMMAND_SECONDS (default 8) after the turn, with the CLI's task
#                 lines and its output in a file
#   ...bgbreaks... the same, but the build fails with exit code 101
#   ...links...   an answer naming addresses with and without a scheme, in code and in a fence
#   ...subcalls... one subagent that makes a dozen calls of its own (lines with its
#                 parent_tool_use_id), FAKE_CLAUDE_SUBCALL_SECONDS (default 0.6) apart
#   ...tasks...   a task list of three (TaskCreate, TaskUpdate, as the real CLI v2.1.332 prints
#                 them) that it works through, FAKE_CLAUDE_TASK_SECONDS (default 1.5) a task;
#                 the last one is still to do when the turn ends. For the task card. (Its case
#                 comes before ...ask..., which the word contains)
#   anything else text, three tool calls, text, result
#
# Everything it was started with is logged in $FAKE_CLAUDE_LOG (default /tmp/fake-claude):
#   args.log (one line per start), stdin.log (every line received), env.log (is the API key set).
log="${FAKE_CLAUDE_LOG:-/tmp/fake-claude}"
mkdir -p "$log"
printf '%s\n' "$*" >> "$log/args.log"
printf 'ANTHROPIC_API_KEY=%s\n' "${ANTHROPIC_API_KEY:+set}" >> "$log/env.log"

sid="fake-$$"
# The model id of the init event: what "Default" stands for (FAKE_CLAUDE_MODEL, with a context
# tag as the real CLI can append one), or the full id of the alias given with --model.
model="${FAKE_CLAUDE_MODEL:-claude-opus-5-5[1m]}"
prev=
for a in "$@"; do
  [ "$prev" = "--resume" ] && sid=$a
  if [ "$prev" = "--model" ]; then
    case "$a" in
      fable) model=claude-fable-5-2 ;;
      opus) model=claude-opus-5-5 ;;
      sonnet) model=claude-sonnet-5 ;;
      haiku) model=claude-haiku-4-5-20251001 ;;
      *) model=$a ;;
    esac
  fi
  prev=$a
done
step="${FAKE_CLAUDE_DELAY:-0.12}"

init() { printf '{"type":"system","subtype":"init","session_id":"%s","tools":["Read"],"model":"%s"}\n' "$sid" "$model"; }
# The usage limits as the real CLI (v2.1.332) reports them before a request: FAKE_CLAUDE_LIMITS is
# "<five-hour fraction> <weekly fraction>", default "0.42 0.18".
limits() {
  set -- ${FAKE_CLAUDE_LIMITS:-0.42 0.18}
  now=$(date +%s)
  printf '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":%s,"resetsAt":%s,"status":"allowed"},"seven_day":{"utilization":%s,"resetsAt":%s,"status":"allowed"}}},"session_id":"%s"}\n' \
    "$1" $((now + 8100)) "$2" $((now + 280000)) "$sid"
}
# usage <context tokens>: a message's usage, as the real CLI puts it on assistant lines
usage() { printf '{"type":"assistant","message":{"model":"%s","role":"assistant","content":[],"usage":{"input_tokens":3,"cache_read_input_tokens":%s,"output_tokens":120}},"parent_tool_use_id":null}\n' "${model%%\[*}" "$1"; }
# delta <json-escaped text>
delta() { printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%s"}},"session_id":"%s","parent_tool_use_id":null}\n' "$1" "$sid"; sleep "$step"; }
# text <json-escaped text>: the complete block that follows its deltas
text() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]},"parent_tool_use_id":null}\n' "$1"; }
# tool <id> <name> <input json>
tool() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"%s","name":"%s","input":%s}]},"parent_tool_use_id":null}\n' "$1" "$2" "$3"; sleep "$step"; }
# tool_result <id> [is_error]
tool_result() { printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","is_error":%s,"content":"x"}]},"parent_tool_use_id":null}\n' "$1" "${2:-false}"; sleep "$step"; }
# The task lines of a subagent, as the real CLI (v2.1.332) prints them.
# task_started <id> <description> <subagent_type> <is_backgrounded>
task_started() { printf '{"type":"system","subtype":"task_started","task_id":"%s","tool_use_id":"%s","description":"%s","subagent_type":"%s","is_backgrounded":%s,"task_type":"local_agent","session_id":"%s"}\n' "$1" "$1" "$2" "$3" "$4" "$sid"; }
# task_progress <id> <description> <tool uses> <tokens>
task_progress() { printf '{"type":"system","subtype":"task_progress","task_id":"%s","tool_use_id":"%s","description":"%s","usage":{"total_tokens":%s,"tool_uses":%s,"duration_ms":1000},"session_id":"%s"}\n' "$1" "$1" "$2" "$4" "$3" "$sid"; }
# task_notification <id> <status>
task_notification() { printf '{"type":"system","subtype":"task_notification","task_id":"%s","tool_use_id":"%s","status":"%s","summary":"done","session_id":"%s"}\n' "$1" "$1" "$2" "$sid"; }
ok() { printf '{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.0123,"modelUsage":{"%s":{"contextWindow":%s}}}\n' "${model%%\[*}" "${FAKE_CLAUDE_WINDOW:-1000000}"; }
aborted() {
  echo '{"type":"control_response","response":{"subtype":"success","request_id":"x","response":{"still_queued":[]}}}'
  echo '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Request was aborted."],"total_cost_usd":0.001}'
}

while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log/stdin.log"
  case "$line" in
    *'"initialize"'*)
      echo '{"type":"control_response","response":{"subtype":"success","request_id":"catalog","response":{"commands":[{"name":"deploy","description":"Ship the current branch to staging","argumentHint":"[environment]"},{"name":"design:ux-copy","description":"(Design) Write or review UX copy","argumentHint":"<copy>","aliases":["ux-copy"]},{"name":"code-review","description":"Review the current diff","argumentHint":"[low|medium|high]","aliases":["review"]},{"name":"compact","description":"Free up context by summarizing the conversation so far","argumentHint":""}],"agents":[{"name":"Explore","description":"Fast read-only search agent"},{"name":"Plan","description":"Designs an implementation plan"}],"models":[{"value":"default","resolvedModel":"claude-opus-9-1","displayName":"Default (recommended)"},{"value":"opus","resolvedModel":"claude-opus-9-1","displayName":"Opus 9.1"},{"value":"sonnet","resolvedModel":"claude-sonnet-9","displayName":"Sonnet 9"},{"value":"claude-opus-5-6","resolvedModel":"claude-opus-5-6","displayName":"Opus 5.6","overflow":true}]}}}' ;;
    *control_request*) aborted ;;
    *error*)
      init
      echo '{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","total_cost_usd":0}' ;;
    *hitlimit*)
      init
      printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":1,"resetsAt":%s,"status":"rejected"}}},"session_id":"%s"}\n' $(($(date +%s) + ${FAKE_CLAUDE_RESET_IN:-8100})) "$sid"
      echo '{"type":"result","subtype":"success","is_error":true,"result":"You'"'"'ve hit your 5-hour limit · resets 12:30am (Europe/Amsterdam)","total_cost_usd":0}' ;;
    *crash*)
      init
      delta "Working "
      echo "boom: the fake CLI crashed on purpose" >&2
      exit 3 ;;
    *long*)
      init
      delta "Let me go through the whole code base. "
      stopped=0
      for i in $(seq 1 200); do
        delta "Step $i is done. "
        # look for an interrupt while "working"
        if IFS= read -r -t 0.2 next; then
          printf '%s\n' "$next" >> "$log/stdin.log"
          case "$next" in *control_request*) aborted; stopped=1; break ;; esac
        fi
      done
      [ "$stopped" = 0 ] && ok ;;
    *outputs*)
      init
      tool t1 Bash '{"command":"cd backend && php artisan test --filter=LoginTest --stop-on-failure --display-warnings --colors=never\n  && echo finished","description":"Run the tests"}'
      out=$(for n in $(seq 1 40); do printf '  ok %s it logs in as user %s\\n' "$n" "$n"; done)
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":"%s\\nTests: 40 passed"}]},"parent_tool_use_id":null}\n' "$out"
      tool t2 Edit "{\"file_path\":\"$PWD/backend/routes/api.php\",\"old_string\":\"Route::get('/a');\",\"new_string\":\"Route::post('/login');\"}"
      tool_result t2
      tool t3 Agent '{"description":"Find the login form","prompt":"Find the login form.\nReport its file.","subagent_type":"Explore"}'
      echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":[{"type":"text","text":"The form is in pages/login.vue.\nIt posts to /api/login."}]}]},"parent_tool_use_id":null}'
      tool t4 Bash '{"command":"npm run lint"}'
      echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t4","is_error":true,"content":"Exit code 1\nlogin.vue:3 unexpected token"}]},"parent_tool_use_id":null}'
      delta "Done."
      text "Done."
      ok ;;
    *deny*)
      init
      delta "I need to run the tests."
      text "I need to run the tests."
      tool t1 Bash '{"command":"php artisan test --filter=LoginTest"}'
      tool_result t1 true
      delta "I was not allowed to run that command."
      text "I was not allowed to run that command."
      echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.004,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{}}]}' ;;
    *tasks*)
      init
      delta "I will do this in three steps."
      text "I will do this in three steps."
      n=0
      for subject in "Read the login controller" "Add the rate limiter" "Run the tests"; do
        n=$((n + 1))
        tool "tc$n" TaskCreate "{\"subject\":\"$subject\",\"description\":\"$subject\",\"activeForm\":\"Working: $subject\"}"
        printf '{"type":"user","message":{"role":"user","content":[{"tool_use_id":"tc%s","type":"tool_result","content":"Task #%s created successfully: %s"}]},"parent_tool_use_id":null,"tool_use_result":{"task":{"id":"%s","subject":"%s"}}}\n' "$n" "$n" "$subject" "$n" "$subject"
      done
      for n in 1 2; do
        tool "tu$n" TaskUpdate "{\"taskId\":\"$n\",\"status\":\"in_progress\"}"
        tool_result "tu$n"
        tool "tr$n" Read "{\"file_path\":\"$PWD/backend/composer.json\"}"
        sleep "${FAKE_CLAUDE_TASK_SECONDS:-1.5}"
        tool_result "tr$n"
        tool "td$n" TaskUpdate "{\"taskId\":\"$n\",\"status\":\"completed\"}"
        tool_result "td$n"
      done
      delta "Two steps are done; the tests are next."
      text "Two steps are done; the tests are next."
      ok ;;
    *question*)
      init
      delta "Before I commit, two questions."
      text "Before I commit, two questions."
      q='{"questions":[{"question":"Everything is still uncommitted in backend and frontend. What do you want?","header":"Commit","options":[{"label":"Commit on a branch (Recommended)","description":"A feature branch per repo with one clean commit. Nothing pushed."},{"label":"Commit straight on main","description":"One commit in both repos on the current branch."},{"label":"Not yet","description":"You want to test or review it yourself first."}],"multiSelect":false},{"question":"Which checks should run first?","header":"Checks","options":[{"label":"Unit tests"},{"label":"Lint","description":"PHP-CS-Fixer and ESLint"},{"label":"Type check"}],"multiSelect":true}]}'
      tool q1 AskUserQuestion "$q"
      echo "{\"type\":\"control_request\",\"request_id\":\"ask-1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"input\":$q,\"tool_use_id\":\"q1\",\"requires_user_interaction\":true}}"
      # waits for the answers (or the skip) the app sends
      IFS= read -r reply
      printf '%s\n' "$reply" >> "$log/stdin.log"
      case "$reply" in
        *'"behavior":"allow"'*)
          answers=$(printf '%s' "$reply" | sed -e 's/.*"answers":{\([^}]*\)}.*/\1/' -e 's/"//g')
          tool_result q1
          delta "Thanks. You answered: $answers"
          text "Thanks. You answered: $answers"
          ok ;;
        *)
          tool_result q1 true
          delta "No answer, so I will leave it as it is."
          text "No answer, so I will leave it as it is."
          ok ;;
      esac ;;
    *ask*)
      init
      delta "I need to run a command first."
      text "I need to run a command first."
      tool t1 Bash '{"command":"rm -rf /tmp/does-not-exist-xyz"}'
      echo '{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf /tmp/does-not-exist-xyz"}}}'
      # No timeout: this waits for the real control_response the app sends when the user clicks
      # Allow or Deny.
      IFS= read -r reply
      printf '%s\n' "$reply" >> "$log/stdin.log"
      case "$reply" in
        *'"behavior":"allow"'*)
          tool_result t1
          delta "Done, I ran it."
          text "Done, I ran it."
          ok ;;
        *)
          tool_result t1 true
          delta "Understood, I will not run that."
          text "Understood, I will not run that."
          echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.002,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{}}]}' ;;
      esac ;;
    *fail*)
      init
      tool t1 Read "{\"file_path\":\"$PWD/backend/missing.php\"}"
      tool_result t1 true
      delta "That file does not exist."
      text "That file does not exist."
      ok ;;
    *devserver*)
      init
      delta "I'll start the dev server."
      text "I'll start the dev server."
      tool t1 Bash '{"command":"cd frontend && npm run dev","run_in_background":true}'
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":false,"content":"\\n  VITE v5.4.0  ready in 312 ms\\n\\n  ➜  Local:   http://localhost:5173/\\n  ➜  Network: use --host to expose\\n"}]},"parent_tool_use_id":null}\n'
      sleep "$step"
      delta "The dev server runs at http://localhost:5173. See the [Vite docs](https://vite.dev/guide/) for options."
      text "The dev server runs at http://localhost:5173. See the [Vite docs](https://vite.dev/guide/) for options."
      ok ;;
    *bgcommand*|*bgbreaks*)
      init
      # an id of its own, as the real CLI gives each: the app ignores one it has already
      bgs=$((${bgs:-0} + 1)) bg="bg$$-$bgs" bgcall="b$$-$bgs"
      bgout="$log/$bg.output"
      : > "$bgout"
      delta "I'll build the release app in the background."
      text "I'll build the release app in the background."
      tool "$bgcall" Bash '{"command":"cargo build --release","description":"Build the release app for macOS and Linux with every feature on","run_in_background":true}'
      printf '{"type":"system","subtype":"task_started","task_id":"%s","tool_use_id":"%s","description":"Build the release app for macOS and Linux with every feature on","is_backgrounded":true,"task_type":"local_bash","session_id":"%s"}\n' "$bg" "$bgcall" "$sid"
      printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","is_error":false,"content":"Command running in background with ID: %s. Output is being written to: %s. You will be notified when it completes. To check interim output, use Read on that file path."}]},"parent_tool_use_id":null}\n' "$bgcall" "$bg" "$bgout"
      sleep "$step"
      delta "The build runs; I'll tell you when it is done."
      text "The build runs; I'll tell you when it is done."
      ok
      status=completed code=0
      case "$line" in *bgbreaks*) status=failed code=101 ;; esac
      # the command ends after the turn, as a real background command does
      ( for n in $(seq 1 "${FAKE_CLAUDE_COMMAND_SECONDS:-8}"); do
          printf '   Compiling crate_%s v0.%s.0\n' "$n" "$n" >> "$bgout"
          sleep 1
        done
        [ "$code" = 0 ] && echo '    Finished release' >> "$bgout" || echo 'error: could not compile `tandom`' >> "$bgout"
        printf '{"type":"system","subtype":"task_notification","task_id":"%s","tool_use_id":"%s","status":"%s","output_file":"%s","summary":"Background command \\"Build the release app\\" %s (exit code %s)","session_id":"%s"}\n' "$bg" "$bgcall" "$status" "$bgout" "$status" "$code" "$sid" ) & ;;
    *links*)
      init
      delta 'Addresses: open localhost:3000/login, the API at `http://127.0.0.1:8000`, the Herd site klant-x.test, docs at www.rust-lang.org and https://vite.dev/guide/.\n\n```sh\ncurl localhost:3000\n```'
      text 'Addresses: open localhost:3000/login, the API at `http://127.0.0.1:8000`, the Herd site klant-x.test, docs at www.rust-lang.org and https://vite.dev/guide/.\n\n```sh\ncurl localhost:3000\n```'
      ok ;;
    *subcalls*)
      init
      delta "I'll let a subagent look at this."
      text "I'll let a subagent look at this."
      tool a1 Agent '{"description":"Find the login form","prompt":"...","subagent_type":"Explore"}'
      for n in 1 2 3 4 5 6 7 8 9 10 11 12; do
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"s%s","name":"Read","input":{"file_path":"/tmp/fake/src/page_%s.php"}}]},"parent_tool_use_id":"a1"}\n' "$n" "$n"
        sleep "${FAKE_CLAUDE_SUBCALL_SECONDS:-0.6}"
        printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"s%s","is_error":false,"content":"x"}]},"parent_tool_use_id":"a1"}\n' "$n"
      done
      tool_result a1
      delta "Found it."
      text "Found it."
      ok ;;
    *subagent*)
      init
      delta "I'll let two subagents look at this."
      text "I'll let two subagents look at this."
      tool a1 Task '{"description":"Find the login form","prompt":"...","subagent_type":"Explore"}'
      task_started a1 "Find the login form" Explore false
      tool a2 Agent '{"description":"Review the API routes","prompt":"...","run_in_background":true}'
      task_started a2 "Review the API routes" general-purpose true
      tool_result a2
      # a call of the background one that is still running when the turn ends (its row must
      # not turn "failed"); its result comes after the turn, with the task's end
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"sleep 20"}}]},"parent_tool_use_id":"a2"}\n'
      secs="${FAKE_CLAUDE_AGENT_SECONDS:-6}"
      for n in $(seq 1 "$secs"); do
        task_progress a1 "Running Reading pages/login_$n.vue" "$n" $((n * 2100))
        task_progress a2 "Running Reading routes/api_$n.php" "$n" $((n * 1800))
        sleep 1
      done
      task_notification a1 completed
      tool_result a1
      delta "Found the form; the route review goes on in the background."
      text "Found the form; the route review goes on in the background."
      ok
      # the background one ends after the turn, as the real CLI's do
      ( sleep "$secs"
        printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"b1","is_error":false,"content":"x"}]},"parent_tool_use_id":"a2"}\n'
        task_notification a2 completed ) & ;;
    *)
      case "$line" in *slow*) sleep 4 ;; esac
      init
      limits
      echo 'this line is not json'
      delta "I'll add the controller and route in "
      delta "**backend**, then the page in "
      delta "**frontend**."
      text "I'll add the controller and route in **backend**, then the page in **frontend**."
      tool t1 Edit "{\"file_path\":\"$PWD/backend/app/Http/Controllers/LoginController.php\",\"old_string\":\"class A\\n{\\n}\",\"new_string\":\"class A\\n{\\n    public function login() {}\\n    public function logout() {}\\n}\"}"
      tool_result t1
      tool t2 Edit "{\"file_path\":\"$PWD/backend/routes/api.php\",\"old_string\":\"Route::get('/a');\",\"new_string\":\"Route::post('/login');\"}"
      tool_result t2
      tool t3 Write "{\"file_path\":\"$PWD/frontend/pages/login.vue\",\"content\":\"<template>\\n  <form />\\n</template>\\n\"}"
      tool_result t3
      usage "${FAKE_CLAUDE_CONTEXT:-184000}"
      delta "Done (model: $model). The endpoint is "
      delta "\`POST /api/login\`; the page posts to it "
      delta "and stores the token.\\n\\n"
      delta "\`\`\`php\\nRoute::post('/login', "
      delta "[LoginController::class, 'store']);\\n\`\`\`"
      text "Done (model: $model). The endpoint is \`POST /api/login\`; the page posts to it and stores the token.\\n\\n\`\`\`php\\nRoute::post('/login', [LoginController::class, 'store']);\\n\`\`\`"
      ok ;;
  esac
done
