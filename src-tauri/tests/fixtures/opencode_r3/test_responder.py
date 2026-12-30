import http.client, unittest
from responder import activate, server, events_seen, cold_idle, inputs

class ColdResponder(unittest.TestCase):
    def test_incoming(self):
        self.addCleanup(server.server_close)
        activate("cold")
        conn = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=2)
        self.addCleanup(conn.close)
        conn.request("POST", "/v1/chat/completions", '{"model":"echo","messages":[{"role":"system","content":"wrong"},{"role":"user","name":"wrong","content":[{"type":"text","text":"actual","extra":"wrong"}]}]}')
        self.assertFalse(cold_idle())
        self.assertEqual(events_seen.get_nowait(), ("/v1/chat/completions", "echo"))
        self.assertEqual(inputs.get_nowait(), ['actual'])
        self.assertIn(b"[DONE]",conn.getresponse().read())

if __name__ == "__main__":
    unittest.main()
