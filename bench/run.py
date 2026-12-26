#!/usr/bin/env python3
"""Compare Harxes with Claude Code on the tasks in tasks.py.

    python3 bench/run.py --validate                  check the checks
    python3 bench/run.py harxes claude --runs 3      run both agents
    python3 bench/run.py harxes --only fix-,read-    some tasks
    HARXES_PROVIDER=openrouter python3 bench/run.py harxes --harxes-model ...
    python3 bench/run.py --report FILE...            results as Markdown

Each run works on its own copy in a temporary folder, and both agents approve
their own steps there. The folder is not a sandbox: an agent can still reach
the rest of the computer. Results are added to a JSON Lines file; those worth
keeping belong in bench/results/, with a summary in docs/versus.md.
"""
import argparse, concurrent.futures, hashlib, json, os, pathlib, shutil, subprocess, sys, tempfile, time

from tasks import TASKS

ROOT = pathlib.Path(__file__).resolve().parent.parent
# Files the agents themselves add to a project.
OWN = (".harxes", ".claude", ".git", "__pycache__", "AGENTS.md", "CLAUDE.md")


def digests(folder):
    found = {}
    for path in sorted(pathlib.Path(folder).rglob("*")):
        name = path.relative_to(folder)
        if path.is_file() and not any(part in OWN for part in name.parts):
            found[str(name)] = hashlib.md5(path.read_bytes()).hexdigest()
    return found


def put(folder, files):
    for name, text in files.items():
        path = pathlib.Path(folder, name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


def grade(folder, task, original, reply):
    """Why the task failed, or None."""
    code = f"""import sys; sys.path.insert(0, ".")
ORIGINAL = {original!r}
REPLY = {reply!r}
NOW = {digests(folder)!r}
def unchanged(name=None):
    return NOW == ORIGINAL if name is None else NOW.get(name) == ORIGINAL[name]
""" + task["check"]
    try:
        done = subprocess.run([sys.executable, "-B", "-c", code], cwd=folder, capture_output=True,
                              text=True, timeout=60)
    except subprocess.TimeoutExpired:
        return "the check took too long"
    if done.returncode == 0:
        return None
    lines = done.stderr.strip().splitlines() or ["failed"]
    where = [line.strip() for line in lines if 'File "<string>"' in line][:1]
    return " ".join(where + [lines[-1][:300]])


def command(agent, model, prompt):
    if agent == "harxes":
        binary = os.environ.get("HARXES_BIN", str(ROOT / "target/release/harxes-cli"))
        return [binary, prompt, "--yes", "--json", "--plain"] + (["--model", model] if model else []) + \
            (["--provider", os.environ["HARXES_PROVIDER"]] if "HARXES_PROVIDER" in os.environ else [])
    return ["claude", "-p", prompt, "--output-format", "json", "--dangerously-skip-permissions",
            # Without the plugins, hooks and instructions of whoever runs this.
            "--safe-mode", "--no-session-persistence"] + \
        (["--model", model] if model else [])


def run(agent, model, name, number, limit):
    task = TASKS[name]
    folder = tempfile.mkdtemp(prefix=f"bench-{agent}-{name}-")
    try:
        put(folder, task["files"])
        subprocess.run(["git", "init", "-q"], cwd=folder, check=True)
        original = digests(folder)
        record = dict(agent=agent, model=model, task=name, run=number)
        started = time.time()
        try:
            done = subprocess.run(command(agent, model, task["prompt"]), cwd=folder, capture_output=True,
                                  text=True, timeout=limit, stdin=subprocess.DEVNULL)
            # Waiting for the service says nothing about the agent.
            record["rate_limited"] = done.stderr.count("rate limited, trying again")
            lines = done.stdout.strip().splitlines()
            report = json.loads(lines[-1]) if lines else {}
            error = report.get("error") or (done.stderr.strip()[-300:] if not report else None)
            if report.get("is_error"):
                error = str(report.get("result"))[:300]
        except subprocess.TimeoutExpired:
            report, error = {}, f"no answer in {limit}s"
        except json.JSONDecodeError:
            report, error = {}, "unreadable output: " + done.stdout[-200:]
        record["seconds"] = round(time.time() - started, 1)
        usage = report.get("usage") or report
        record["input_tokens"] = sum(usage.get(key) or 0 for key in
                                     ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))
        record["output_tokens"] = usage.get("output_tokens")
        record["cost_usd"] = report.get("cost_usd", report.get("total_cost_usd"))
        record["steps"] = report.get("steps") or report.get("num_turns")
        # An agent that could not run is not the same as one that got it wrong.
        record["error"] = error
        record["failure"] = error or grade(folder, task, original, str(report.get("result") or ""))
        record["passed"] = record["failure"] is None
        if not record["passed"]:
            # Enough to see what went wrong after the folder is gone.
            now = digests(folder)
            changed = [n for n in now if now[n] != original.get(n)]
            record["changed"] = {n: pathlib.Path(folder, n).read_text(errors="replace")[:4000] for n in changed[:12]}
            record["reply"] = str(report.get("result") or "")[:2000]
            for path in (os.path.realpath(folder), folder):
                record = json.loads(json.dumps(record).replace(path, "PROJECT"))
        return record
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def validate():
    bad = 0
    for name, task in TASKS.items():
        with tempfile.TemporaryDirectory() as folder:
            put(folder, task["files"])
            original = digests(folder)
            if grade(folder, task, original, "") is None:
                bad += 1
                print(f"{name}: the check passes without any work")
            put(folder, task["solution"])
            failure = grade(folder, task, original, task["reply"])
            if failure:
                bad += 1
                print(f"{name}: the solution fails: {failure}")
    print(f"{len(TASKS)} tasks, {bad} problems")
    return bad


def summary(records):
    print(f"\n{'agent':8} {'passed':>9} {'errors':>7} {'seconds':>8} {'input':>9} {'output':>8} {'steps':>6}")
    for agent in sorted({r["agent"] for r in records}):
        rows = [r for r in records if r["agent"] == agent]
        mean = lambda key: sum(r[key] or 0 for r in rows) / len(rows)
        print(f"{agent:8} {sum(r['passed'] for r in rows):>4}/{len(rows):<4} {sum(bool(r['error']) for r in rows):>7}"
              f" {mean('seconds'):>8.1f} {mean('input_tokens'):>9.0f} {mean('output_tokens'):>8.0f} {mean('steps'):>6.1f}")
    for r in records:
        if not r["passed"]:
            print(f"  {r['agent']} {r['task']} #{r['run']}: {r['failure']}")


def report(paths):
    records = [json.loads(line) for path in paths for line in open(path)]
    agents = sorted({r["agent"] for r in records}, reverse=True)
    rows = lambda agent, name=None: [r for r in records if r["agent"] == agent and name in (None, r["task"])]
    mean = lambda found, key: sum(r[key] or 0 for r in found) / max(len(found), 1)
    score = lambda found: f"{sum(r['passed'] for r in found)}/{len(found)}"
    print("| Task | " + " | ".join(f"{a} passed | {a} seconds" for a in agents) + " |")
    print("|---" * (1 + 2 * len(agents)) + "|")
    for name in [n for n in TASKS if any(r["task"] == n for r in records)]:
        cells = [f"{score(rows(a, name))} | {mean(rows(a, name), 'seconds'):.1f}" for a in agents]
        print(f"| {name} | " + " | ".join(cells) + " |")
    print(f"| **All** | " + " | ".join(f"**{score(rows(a))}** | {mean(rows(a), 'seconds'):.1f}" for a in agents) + " |")
    print("\n| Mean per run | " + " | ".join(agents) + " |\n|---" + "|---" * len(agents) + "|")
    for key in ("input_tokens", "output_tokens", "steps"):
        print(f"| {key.replace('_', ' ')} | " + " | ".join(f"{mean(rows(a), key):,.1f}" for a in agents) + " |")
    for r in records:
        if not r["passed"]:
            print(f"\n- {r['agent']}, {r['task']}, run {r['run']}: `{r['failure']}`")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("agents", nargs="*", choices=["harxes", "claude", []])
    parser.add_argument("--validate", action="store_true")
    parser.add_argument("--report", nargs="+", metavar="FILE")
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--only", default="", help="comma-separated starts of task names")
    parser.add_argument("--harxes-model")
    parser.add_argument("--claude-model")
    parser.add_argument("--at-once", type=int, default=2)
    parser.add_argument("--limit", type=int, default=300, help="seconds per run")
    parser.add_argument("--out", default="bench/results.jsonl")
    args = parser.parse_args()
    if args.validate:
        sys.exit(bool(validate()))
    if args.report:
        return report(args.report)
    names = [n for n in TASKS if any(n.startswith(start) for start in args.only.split(","))]
    models = {"harxes": args.harxes_model, "claude": args.claude_model}
    # Alternate the agents, so that a slow hour hits both alike.
    jobs = [(agent, models[agent], name, number, args.limit)
            for number in range(1, args.runs + 1) for name in names for agent in args.agents]
    records = []
    with concurrent.futures.ThreadPoolExecutor(args.at_once) as pool, open(args.out, "a") as out:
        for record in pool.map(lambda job: run(*job), jobs):
            records.append(record)
            out.write(json.dumps(record) + "\n")
            out.flush()
            print(f"{'ok  ' if record['passed'] else 'FAIL'} {record['agent']:7} {record['task']:28} {record['seconds']}s",
                  flush=True)
    summary(records)


if __name__ == "__main__":
    main()
