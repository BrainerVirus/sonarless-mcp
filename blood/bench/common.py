"""Starts the fake SonarQube and drives an engine binary over stdio."""
import json, os, subprocess, urllib.request

OUT = os.environ.get("BENCH_BIN", "/tmp/opencode/blood-bench")


class Sonar:
    def __init__(self):
        self.proc = subprocess.Popen([f"{OUT}/fakesonar"], stdout=subprocess.PIPE, text=True)
        self.url = "http://" + self.proc.stdout.readline().strip()

    def set(self, answers):
        req = urllib.request.Request(self.url + "/__set", json.dumps(answers).encode(), method="PUT")
        urllib.request.urlopen(req).read()

    def log(self):
        return json.load(urllib.request.urlopen(self.url + "/__log"))

    def close(self):
        self.proc.kill()
        self.proc.wait()


class Engine:
    def __init__(self, binary, url, **env):
        base = {"PATH": os.environ["PATH"], "SONARLESS_URL": url, "SONARLESS_TOKEN": "tok", **env}
        self.proc = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=base)

    def send(self, line):
        self.proc.stdin.write(line if isinstance(line, bytes) else line.encode())
        self.proc.stdin.write(b"\n")
        self.proc.stdin.flush()

    def ask(self, line):
        self.send(line)
        return self.proc.stdout.readline()

    def rpc(self, method, params=None, id=1):
        return self.ask(json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params or {}}))

    def call(self, tool, args):
        return self.rpc("tools/call", {"name": tool, "arguments": args})

    def status(self, key):
        with open(f"/proc/{self.proc.pid}/status") as f:
            return next(int(line.split()[1]) for line in f if line.startswith(key + ":"))

    def private(self):
        """MiB that go away with this process: what each extra copy costs."""
        with open(f"/proc/{self.proc.pid}/smaps_rollup") as f:
            return sum(int(line.split()[1]) for line in f if line.startswith("Private_")) / 1024

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(10)
