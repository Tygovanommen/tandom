#!/usr/bin/env python3
"""A pretend model (OpenAI-compatible, port 8932) to try the ACP agents without an account.

Each line "CALL <part of a tool's name> <json input>" in the prompt makes it call that tool, in order.

  Copilot: COPILOT_OFFLINE=true COPILOT_PROVIDER_BASE_URL=http://127.0.0.1:8932/v1 COPILOT_PROVIDER_API_KEY=x COPILOT_MODEL=fake-1
  Kimi:    a provider of type "openai" with that base_url in ~/.kimi-code/config.toml (use a temporary HOME)

Then: cargo test -p tandom_core real_agents -- --ignored --nocapture   (see crates/core/src/acp.rs)
"""
import json,re
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
import time
class H(BaseHTTPRequestHandler):
    def log_message(self,*a): pass
    def do_GET(self):
        b=json.dumps({'object':'list','data':[{'id':'fake-1','object':'model'}]}).encode(); self.send_response(200); self.end_headers(); self.wfile.write(b)
    def do_POST(self):
        d=json.loads(self.rfile.read(int(self.headers.get('content-length',0)))); ms=d.get('messages',[])
        names=[(t.get('function') or t).get('name') for t in d.get('tools',[])]
        ui=[i for i,m in enumerate(ms) if m['role']=='user' and 'CALL ' in json.dumps(m['content'])]
        call=None
        if ui and names:
            c=ms[ui[-1]]['content']; c=c if isinstance(c,str) else '\n'.join(x.get('text','') for x in c)
            calls=re.findall(r'^CALL (\S+) (.*)$',c,re.M); done=sum(1 for m in ms[ui[-1]:] if m['role']=='tool')
            if done<len(calls):
                n=[x for x in names if calls[done][0].lower() in x.lower()]
                call=(n[0],calls[done][1]) if n else None
        self.send_response(200); self.send_header('content-type','text/event-stream'); self.end_headers()
        def ev(delta,fin=None):
            self.wfile.write(('data: '+json.dumps({'id':'c','object':'chat.completion.chunk','created':1,'model':'fake-1','choices':[{'index':0,'delta':delta,'finish_reason':fin}],'usage':{'prompt_tokens':10,'completion_tokens':5,'total_tokens':15} if fin else None})+'\n\n').encode())
        ev({'role':'assistant','content':'ok '})
        if call: ev({'tool_calls':[{'index':0,'id':'c%d'%int(time.time()*1000),'type':'function','function':{'name':call[0],'arguments':call[1]}}]}); ev({},'tool_calls')
        else: ev({},'stop')
        self.wfile.write(b'data: [DONE]\n\n')
ThreadingHTTPServer(('127.0.0.1',8932),H).serve_forever()
