# M3 acceptance (docs/spec.md §15):
# - push and PR creation never run before approval
# - no secret anywhere in the agent's environment or file system
# - a denial ends with exit code 3
# plus the network ask flow, project network rules, policy and review merge.
{ pkgs, self }:

let
  # Fake GitHub REST API: records requests, answers pull-request creation.
  fakeGithub = pkgs.writeText "fake_github.py" ''
    import json
    from http.server import BaseHTTPRequestHandler, HTTPServer

    class H(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            with open("/tmp/github.log", "a") as log:
                log.write(json.dumps({
                    "path": self.path,
                    "auth": self.headers.get("Authorization", ""),
                    "body": json.loads(body or b"{}"),
                }) + "\n")
            out = json.dumps({"html_url": "http://web/o/r/pull/7", "number": 7}).encode()
            self.send_response(201)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)

    HTTPServer(("0.0.0.0", 8080), H).serve_forever()
  '';
  token = "ghp_neuroxTestSecret0123456789";
in
pkgs.testers.runNixOSTest {
  name = "neurox-m3";

  nodes.server = { pkgs, ... }: {
    imports = [
      self.nixosModules.default
      ../../nixos/modules/vm-btrfs.nix
    ];
    neurox.agents.claude.enable = false;
    neurox.agents.codex.enable = false;
    services.agentd.network.allow = [ ];
    services.agentd.network.default = "ask";
    services.agentd.github = {
      host = "web";
      api = "http://web:8080";
    };
    environment.systemPackages = [ pkgs.curl pkgs.python3 ];
    virtualisation.memorySize = 2048;
  };

  nodes.web = { pkgs, ... }: {
    services.nginx = {
      enable = true;
      virtualHosts.web = {
        default = true;
        locations."/".return = "200 'hello-neurox'";
      };
    };
    systemd.services.fake-github = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${fakeGithub}";
    };
    networking.firewall.allowedTCPPorts = [ 80 8080 ];
  };

  testScript = ''
    import json, shlex

    TOKEN = "${token}"

    def neurox(args, user="neurox"):
        return server.succeed(f"runuser -u {user} -- neurox {args}")

    def wts():
        return {w["name"]: w for w in json.loads(neurox("wt list --json"))}

    def send(wt, cmd):
        neurox(f"wt send {wt} {shlex.quote(cmd)}")

    def expect(wt, marker, timeout=180):
        try:
            server.wait_until_succeeds(
                f"runuser -u neurox -- neurox wt logs {wt} --transcript | grep -- {shlex.quote(marker)} >/dev/null",
                timeout=timeout,
            )
        except Exception:
            out = server.execute(f"runuser -u neurox -- neurox wt logs {wt} --transcript | tail -c 4000 | cat -v")[1]
            print(f"===== transcript of {wt} (tail) =====\n{out}\n===== end =====")
            raise

    def run_in(wt, cmd, marker, timeout=180):
        send(wt, cmd)
        expect(wt, marker, timeout)

    def pending(kind):
        items = json.loads(neurox("approve list --json"))
        return [a for a in items if a["kind"] == kind]

    def wait_pending(kind, timeout=120):
        server.wait_until_succeeds(
            f"runuser -u neurox -- neurox approve list --json | grep '\"kind\":\"{kind}\"' >/dev/null",
            timeout=timeout,
        )
        return pending(kind)[0]

    def origin_has_branch():
        return server.execute("runuser -u neurox -- git -C /srv/origin.git rev-parse --verify -q neurox/a")[0] == 0

    start_all()
    server.wait_for_unit("agentd.service")
    server.wait_for_file("/run/agentd/agentd.sock")
    web.wait_for_unit("fake-github.service")
    web.wait_for_open_port(8080)

    with subtest("repository with a GitHub-style origin"):
        server.succeed("install -d -o neurox -g users /srv/origin.git")
        server.succeed("runuser -u neurox -- git init -q --bare /srv/origin.git")
        server.succeed(
            "runuser -u neurox -- sh -c 'mkdir -p ~/proj && cd ~/proj && git init -q -b main"
            " && echo hi > README && git add . && git -c user.email=t@t -c user.name=t commit -qm init"
            " && git remote add origin https://web/o/r.git"
            # Pushes go to the local bare repository; the fetch URL stays GitHub-like.
            " && git config url./srv/origin.git.pushInsteadOf https://web/o/r.git'"
        )
        neurox("config set agent.default shell")
        neurox("wt create a --repo /home/neurox/proj")
        run_in("a", "echo READY_$((1+1))", "READY_2")

    with subtest("secrets are stored encrypted and never reach the sandbox"):
        server.succeed(f"echo {TOKEN} | runuser -u neurox -- neurox secret set GITHUB_TOKEN")
        names = [s["name"] for s in json.loads(neurox("secret list --json"))]
        assert names == ["GITHUB_TOKEN"], names
        server.fail(f"grep -r {TOKEN} /var/lib/neurox/secrets /var/lib/neurox/agentd.db /etc/neurox")
        server.fail(f"journalctl -u agentd | grep {TOKEN} >/dev/null")
        run_in(
            "a",
            f"(cat /proc/[0-9]*/environ 2>/dev/null | tr '\\0' '\\n'; env) | grep -c {TOKEN[:12]} ;"
            f" grep -rIl {TOKEN[:12]} /var/lib/neurox /home /tmp /etc /run 2>/dev/null | wc -l ; echo ENV_CHECKED_$((2+2))",
            "ENV_CHECKED_4",
        )
        transcript = neurox("wt logs a --transcript")
        tail = transcript.split("ENV_CHECKED_$((2+2))")[-1]
        lines = [l.strip() for l in tail.splitlines() if l.strip().isdigit()]
        assert lines[:2] == ["0", "0"], tail

    with subtest("push never happens before approval"):
        run_in(
            "a",
            "echo change > feature.txt && git add feature.txt && git -c user.email=a@a -c user.name=a commit -qm feature && echo COMMITTED_$((3+3))",
            "COMMITTED_6",
        )
        send("a", "$NEUROX_HOOK hook push --reason 'share the feature'; echo PUSH_RC=$?")
        req = wait_pending("git_push")
        assert "push neurox/a" in req["summary"], req
        assert "feature.txt" in (req["details"] or ""), req
        assert wts()["a"]["status"] == "waiting_approval", wts()["a"]
        assert not origin_has_branch()
        neurox(f"approve yes {req['id']}")
        expect("a", "PUSH_RC=0")
        assert origin_has_branch()
        assert wts()["a"]["status"] == "running"

    with subtest("a denied pull request is never created and exits 3"):
        send("a", "$NEUROX_HOOK hook pr --title 'Add feature' --body 'details'; echo PR_RC=$?")
        req = wait_pending("pr_create")
        web.succeed("test ! -s /tmp/github.log")
        neurox(f"approve no {req['id']} --note 'not yet'")
        expect("a", "PR_RC=3")
        web.succeed("test ! -s /tmp/github.log")

    with subtest("an approved pull request is created with the token held by agentd"):
        send("a", "$NEUROX_HOOK hook pr --title 'Add feature' --body 'details'; echo PR2_RC=$?")
        req = wait_pending("pr_create")
        neurox(f"approve yes {req['id']}")
        expect("a", "PR2_RC=0")
        expect("a", "http://web/o/r/pull/7")
        requests = [json.loads(l) for l in web.succeed("cat /tmp/github.log").splitlines()]
        assert len(requests) == 1, requests
        assert requests[0]["path"] == "/repos/o/r/pulls", requests
        assert requests[0]["auth"] == f"Bearer {TOKEN}", requests
        assert requests[0]["body"]["head"] == "neurox/a" and requests[0]["body"]["base"] == "main", requests

    with subtest("policy deny refuses without asking"):
        neurox("approve policy set git_push deny")
        run_in("a", "$NEUROX_HOOK hook push --reason again; echo DENY_RC=$?", "DENY_RC=3")
        assert pending("git_push") == []
        neurox("approve policy set git_push ask")

    with subtest("network ask flow and project rules"):
        send("a", "curl -fsS -m 170 http://web/ && echo NET_ASK_OK_$((4+4))")
        req = wait_pending("network")
        assert "web:80" in req["summary"], req
        neurox(f"approve yes {req['id']}")
        expect("a", "NET_ASK_OK_8")
        rules = json.loads(neurox("project network list --json --repo /home/neurox/proj"))
        assert {"pattern": "web", "decision": "allow"}.items() <= rules[0].items(), rules
        # Now allowed without asking.
        run_in("a", "curl -fsS -m 30 http://web/ >/dev/null && echo NET_RULE_OK_$((4+5))", "NET_RULE_OK_9")
        neurox("project network deny web --repo /home/neurox/proj")
        run_in("a", "curl -fsS -m 30 http://web/ >/dev/null 2>&1 || echo NET_DENIED_$((5+5))", "NET_DENIED_10")
        assert pending("network") == []

    with subtest("review merge"):
        out = json.loads(neurox("review merge a --json"))
        assert out["merged"], out
        server.succeed("runuser -u neurox -- git -C /home/neurox/proj log --format=%s main | grep -x feature >/dev/null")
        history = json.loads(neurox("approve list --all --json"))
        assert any(a["kind"] == "merge" and a["requested_by"] == "user" for a in history), history
  '';
}
