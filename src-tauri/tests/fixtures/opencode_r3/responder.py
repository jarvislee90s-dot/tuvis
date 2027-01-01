import queue, json, http.server, threading, select
events_seen = queue.Queue()
inputs = queue.Queue()
permits = queue.Queue()

class Stub(http.server.BaseHTTPRequestHandler):
    timeout = 2

    def log_message(self, *args):
        pass

    def do_POST(self):
        size = int(self.headers.get('content-length', 0))
        if not 0 < size <= 1048576:
            self.send_error(400)
            return
        data = json.loads(self.rfile.read(size))
        model = data.get('model')
        # 仅留用户正文和图像输入，不把系统提示或元数据当成消费证据。
        parts = []
        for message in data.get("messages", []):
            if message.get("role") != "user":
                continue
            content = message.get("content")
            if isinstance(content, str):
                parts.append(content)
            elif isinstance(content, list):
                for part in content:
                    if part.get("type") == "text" and isinstance(part.get("text"), str):
                        parts.append(part["text"])
                    elif part.get("type") == "image_url":
                        parts.append(part["image_url"]["url"])
        inputs.put(parts)
        events_seen.put((self.path, model))
        if self.path not in ('/v1/chat/completions', '/chat/completions') or model != 'echo':
            self.send_error(404)
            return
        if getattr(self.server, "gated", False) and not permits.get(timeout=55):
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Connection', 'close')
        self.end_headers()
        for (obj, reason) in (({'role': 'assistant', 'content': 'isolated stub response'}, None), ({}, 'stop')):
            line = json.dumps({'id': 'chatcmpl-test', 'object': 'chat.completion.chunk', 'created': 1670000000, 'model': 'echo', 'choices': [{'index': 0, 'delta': obj, 'finish_reason': reason}]})
            self.wfile.write(('data: ' + line + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')
        self.wfile.flush()
server = http.server.HTTPServer(('127.0.0.1', 0), Stub)

def activate(mode):
    if mode == "start":
        threading.Thread(target=server.serve_forever, daemon=True).start()
        server.serving = True

# 冷启动组还要创建第二个控制终端。按阶段排空回环请求，避免多线程 preexec。
def cold_idle():
    assert not getattr(server, "serving", False)
    if select.select([server], [], [], 0.05)[0]:
        server.handle_request()
        return False
    return events_seen.empty()
