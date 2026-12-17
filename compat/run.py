#!/usr/bin/env python3
"""Run real queries on real Postgres servers and check what querk makes of them.

  python3 compat/run.py                 every server
  python3 compat/run.py postgres:17     only names starting with this

For each query: EXPLAIN as text and as JSON must read as the same tree, the expected
problem must be found, and where the fix is an index, it is created and the query is
measured again. Writes compat/results.json. Needs docker and a built querk binary.
"""
import json, os, pathlib, subprocess, sys, time, datetime, tempfile

HERE = pathlib.Path(__file__).resolve().parent
QUERK = os.environ.get("QUERK_BIN", str(HERE.parent / "target/release/querk"))
TARGETS = [(f"postgres:{v}-alpine", f"Postgres {v}", {}) for v in range(11, 20)] + [
    ("supabase/postgres:17.12.0.009", "Supabase image", {"user": "supabase_admin", "db": "postgres"}),
    ("timescale/timescaledb:2.32.3-pg17", "TimescaleDB 2.32", {"extra": "timescale"}),
    ("citusdata/citus:15.0.0-alpine", "Citus 15.0", {"extra": "citus"}),
    ("google/alloydbomni:16.14.0-bookworm", "AlloyDB Omni 16.14", {}),
]
EXTRA = {
    "timescale": ("CREATE EXTENSION IF NOT EXISTS timescaledb; CREATE TABLE hy (at timestamptz NOT NULL, v int); SELECT create_hypertable('hy','at'); INSERT INTO hy SELECT timestamptz '2026-01-01' + g * interval '10 minutes', g FROM generate_series(1,20000) g; ANALYZE hy;",
                  [{"name": "hypertable", "sql": "SELECT * FROM hy WHERE at > now() - interval '5 years' ORDER BY at DESC LIMIT 10"}]),
    "citus": ("CREATE EXTENSION IF NOT EXISTS citus; CREATE TABLE di (k int, v int); SELECT create_distributed_table('di','k'); INSERT INTO di SELECT g, g FROM generate_series(1,20000) g;",
              [{"name": "distributed table", "sql": "SELECT count(*) FROM di WHERE v < 500", "loose": True}]),
}
KEYS = ("depth", "label", "relation", "index", "subplan", "total_cost", "plan_rows")


class Fail(Exception):
    pass


def sh(*a, stdin=None, check=True):
    r = subprocess.run(a, input=stdin, capture_output=True, text=True)
    if check and r.returncode:
        raise Fail((r.stderr.strip().splitlines() or ["failed"])[-1])
    return r.stdout


class Server:
    def __init__(self, image, opt):
        self.image, self.opt = image, opt
        self.user, self.db = opt.get("user", "postgres"), opt.get("db", "postgres")
        self.name = "querk-compat-%d" % os.getpid()

    def __enter__(self):
        sh("docker", "run", "-d", "--rm", "--name", self.name, "--network", "none", "--memory", "3g", "--shm-size", "512m",
           "-e", "POSTGRES_PASSWORD=x", "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", "PGPASSWORD=x", self.image)
        # First boot runs init scripts and restarts, so wait until it stays up.
        good = 0
        for _ in range(180):
            ok = subprocess.run(["docker", "exec", self.name, "psql", "-h", "127.0.0.1", "-U", self.user, "-d", self.db, "-c", "select 1"], capture_output=True).returncode == 0
            good = good + 1 if ok else 0
            if good >= 4:
                return self
            time.sleep(1)
        raise Fail("server didn't start")

    def __exit__(self, *_):
        subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)

    def sql(self, text, *flags):
        return sh("docker", "exec", "-i", self.name, "psql", "-h", "127.0.0.1", "-X", "-q", "-v", "ON_ERROR_STOP=1", *flags, "-U", self.user, "-d", self.db, stdin=text)

    def explain(self, case, fmt):
        sets = "".join(f"SET {s};\n" for s in case.get("set", []))
        if case.get("noparallel"):
            sets += "SET max_parallel_workers_per_gather=0;\n"
        flags = () if fmt == "TEXT" else ("-A", "-t")
        return self.sql(f"{sets}BEGIN;\nEXPLAIN (ANALYZE, BUFFERS, FORMAT {fmt}) {case['sql']};\nROLLBACK;\n", *flags)


def querk(cmd, *files):
    with tempfile.TemporaryDirectory() as d:
        paths = []
        for i, f in enumerate(files):
            p = pathlib.Path(d, str(i)); p.write_text(f); paths.append(str(p))
        r = subprocess.run([QUERK, cmd, *paths, "--json"], capture_output=True, text=True)
    if r.returncode == 2 or r.returncode < 0:
        raise Fail(r.stderr.strip())
    return json.loads(r.stdout)


def run_case(s, case, version):
    for p in case.get("pre", []):
        s.sql(p + ";")
    sql = case["sql"]
    if version < 12:
        sql = sql.replace(" AS MATERIALIZED ", " AS ")
    case = {**case, "sql": sql}
    raw = s.explain(case, "TEXT")
    text, js = querk("plan", raw), querk("plan", s.explain(case, "JSON"))
    # A rolled-back write still grows the table, which moves the second run's estimates.
    keys = KEYS[:5] if case.get("write") else KEYS
    shape = lambda r: [{k: n.get(k) for k in keys} for n in r["plan"]["nodes"]]
    a, b = shape(text), shape(js)
    if not case.get("loose"):
        if len(a) != len(b):
            raise Fail(f"text has {len(a)} nodes, JSON has {len(b)}")
        for x, y in zip(a, b):
            if x != y:
                raise Fail("text and JSON differ: " + "; ".join(f"{k} {x[k]!r} vs {y[k]!r}" for k in keys if x[k] != y[k]))
    for r in (text, js):
        p = r["plan"]
        root, own = p["nodes"][0]["total_ms"], sum(n["self_ms"] or 0 for n in p["nodes"])
        if root and root > 5 and not (0.6 <= own / root <= 1.4):
            raise Fail(f"node times add up to {own:.1f} ms of {root:.1f} ms ({p['format']})")
    if len(a) < case.get("min", 1):
        raise Fail(f"only {len(a)} nodes")
    out = {"name": case["name"], "nodes": len(a)}
    # Postgres 19 marks pages visible as it reads them, so that problem no longer appears.
    if case.get("rule") and version <= case.get("until", 99):
        hits = [f for f in text["findings"] if f["rule"] == case["rule"]]
        if not hits:
            raise Fail(f"expected {case['rule']}, found {[f['rule'] for f in text['findings']] or 'nothing'}")
        out["rule"] = case["rule"]
        if case.get("apply"):
            fix, undo = hits[0].get("fix"), hits[0].get("rollback")
            if not fix:
                raise Fail("no fix suggested")
            for stmt in fix.split(";\n"):
                s.sql(stmt.rstrip(";") + ";")
            try:
                s.sql("ANALYZE;")
                after = s.explain(case, "TEXT")
                d = querk("diff", raw, after)
                if d["verdict"] != "better":
                    raise Fail(f"the suggested index gave '{d['verdict']}': {d['changes']}")
                out["ms"] = [round(v, 3) for v in d["ms"]]
            finally:
                s.sql(undo)
    return out


def main():
    want = sys.argv[1:]
    cases = json.loads((HERE / "cases.json").read_text())
    results, bad = [], 0
    for image, label, opt in TARGETS:
        if want and not any(image.startswith(w) for w in want):
            continue
        row = {"image": image, "label": label, "passed": [], "failed": []}
        try:
            with Server(image, opt) as s:
                row["server"] = s.sql("SHOW server_version;", "-A", "-t").strip()
                ver = int(s.sql("SHOW server_version_num;", "-A", "-t")) // 10000
                s.sql((HERE / "schema.sql").read_text())
                todo = list(cases)
                if opt.get("extra"):
                    ddl, more = EXTRA[opt["extra"]]
                    s.sql(ddl); todo += more
                for c in todo:
                    try:
                        row["passed"].append(run_case(s, c, ver))
                    except Fail as e:
                        row["failed"].append({"name": c["name"], "why": str(e)[:300]})
        except Fail as e:
            row["failed"].append({"name": "server", "why": str(e)[:300]})
        bad += len(row["failed"])
        print(f"{label:22} {row.get('server','?'):28} {len(row['passed'])} passed, {len(row['failed'])} failed", flush=True)
        for f in row["failed"]:
            print(f"    {f['name']}: {f['why']}", flush=True)
        results.append(row)
    if not want:
        (HERE / "results.json").write_text(json.dumps({"date": datetime.date.today().isoformat(), "servers": results}, indent=1) + "\n")
    sys.exit(1 if bad else 0)


main()
