"""A login form for the M6 VM test (port 80 on the `web` node).

GET /login shows the form; POST /login with password `pw-<user>` sets the
cookie `user=<user>` and greets the user; GET /whoami shows the cookie, so
the test can tell browser profiles apart.
"""

import html
import http.server
import urllib.parse

FORM = b"""<!doctype html><html><head><title>Sign in</title></head><body>
<form method="post" action="/login">
<label for="u">Username</label> <input id="u" name="user">
<label for="p">Password</label> <input id="p" name="pw" type="password">
<button type="submit">Log in</button>
</form></body></html>"""


class Handler(http.server.BaseHTTPRequestHandler):
    def page(self, status, body, headers=()):
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        for k, v in headers:
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.startswith("/login"):
            self.page(200, FORM)
        elif self.path.startswith("/whoami"):
            cookie = self.headers.get("Cookie", "")
            user = "none"
            for part in cookie.split(";"):
                k, _, v = part.strip().partition("=")
                if k == "user":
                    user = v
            body = f"<!doctype html><title>Who</title><p>cookie user {html.escape(user)}</p>"
            self.page(200, body.encode())
        else:
            self.page(404, b"<!doctype html><title>404</title><p>not found</p>")

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        form = urllib.parse.parse_qs(self.rfile.read(length).decode())
        user = form.get("user", [""])[0]
        pw = form.get("pw", [""])[0]
        if user and pw == "pw-" + user:
            body = f"<!doctype html><title>Home</title><h1>Welcome {html.escape(user)}</h1>"
            self.page(200, body.encode(), [("Set-Cookie", f"user={user}; Path=/")])
        else:
            self.page(403, b"<!doctype html><title>Denied</title><h1>Wrong password</h1>")


http.server.ThreadingHTTPServer(("", 80), Handler).serve_forever()
