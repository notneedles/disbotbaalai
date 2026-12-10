"""Isolated Rust build worker and runtime supervisor. No Docker socket is used."""
import argparse
import difflib
import hashlib
import hmac
import http.server
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import signal
import subprocess
import threading
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import uuid

# Discord user IDs allowed to submit code updates. Nobody is allowed when unset.
OWNERS = frozenset(part.strip() for part in os.environ.get("OWNER_IDS", "").split(",") if part.strip())
JOB_ID = re.compile(r"^[0-9a-f]{32}$")
TERMINAL = {"succeeded", "failed", "rolled_back"}
MAX_REPAIRS = 2
REPAIR_TIMEOUT = 360


class CheckFailed(ValueError):
    """A completed compiler/test command rejected the candidate."""


def compiler_feedback(log, start):
    """Keep primary diagnostics and compiler suggestions ahead of long trait traces."""
    diagnostics = []
    with Path(log).open(errors="replace") as stream:
        stream.seek(start)
        for line in stream:
            if not line.startswith('{'):
                continue
            try:
                event = json.loads(line)
            except ValueError:
                continue
            message = event.get('message', {})
            if event.get('reason') != 'compiler-message' or message.get('level') != 'error':
                continue
            diagnostics.append({'message': message.get('message'), 'code': (message.get('code') or {}).get('code'),
                'rendered': (message.get('rendered') or message.get('message', ''))[:6000]})
            if len(diagnostics) >= 6:
                break
    with Path(log).open('rb') as stream:
        stream.seek(max(start, max(0, Path(log).stat().st_size-5000)))
        tail = stream.read().decode(errors='replace')
    if diagnostics:
        text='\n'.join(d['rendered'] for d in diagnostics)
        return diagnostics, text[:14000]+'\n'+tail[-1800:]
    return diagnostics, tail[-16000:]


def atomic_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w") as stream:
        json.dump(value, stream)
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)
    fsync_dir(path.parent)


def fsync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def protected_manifest(original, policy):
    manifest = tomllib.loads(original)
    for target in manifest.get("test", []):
        if target.get("name") == "botai_deployment_policy":
            raise ValueError("The protected policy target cannot be overridden by candidate configuration")
    # Explicit discovery, a fixed harness, and a worker-owned read-only source
    # keep autotests=false and candidate tests from disabling this gate.
    return original + '\n[[test]]\nname = "botai_deployment_policy"\npath = ' + json.dumps(str(Path(policy).resolve())) + '\nharness = true\ntest = true\n'


def allowed(path):
    p = PurePosixPath(path)
    if not path or p.is_absolute() or ".." in p.parts or "\\" in path:
        return False
    if any(part.startswith(".") for part in p.parts):
        return False
    return path in {"Cargo.toml", "Cargo.lock", "README.md"} or (
        len(p.parts) >= 2
        and p.parts[0] in {"src", "tests", "migrations"}
        and p.suffix in {".rs", ".sql"}
        and p.as_posix() != "tests/botai_deployment_policy.rs"
    )


def project_files(root):
    return sorted(p for p in Path(root).rglob("*") if p.is_file() and allowed(p.relative_to(root).as_posix()))


def digest(root):
    value = hashlib.sha256()
    for path in project_files(root):
        value.update(path.relative_to(root).as_posix().encode())
        value.update(path.read_bytes())
    return value.hexdigest()


def copy_project(source, target):
    Path(target).mkdir(parents=True, exist_ok=True)
    for path in project_files(source):
        if path.is_symlink():
            raise ValueError("Source symlinks are not allowed")
        dest = Path(target) / path.relative_to(source)
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(path, dest)


def project_diff(source, target):
    original = {p.relative_to(source).as_posix(): p.read_text() for p in project_files(source)}
    changed = {p.relative_to(target).as_posix(): p.read_text() for p in project_files(target)}
    return "".join("".join(difflib.unified_diff(original.get(path, "").splitlines(True), changed.get(path, "").splitlines(True), fromfile=path, tofile=path)) for path in sorted(original.keys() | changed.keys()))


def notification(job):
    repairs = job.get("repair_attempts", 0)
    if job["status"] == "succeeded":
        suffix = f" after {repairs} automatic repair(s)" if repairs else ""
        return f"Code update {job['id']} is live{suffix}. Checks passed and I restarted. If a request was waiting for this update, send it again: it was not carried out."
    lines = job.get("log_tail", "").splitlines()
    diagnostic = next((line.strip() for line in lines if line.lstrip().startswith(("error:", "error[", "SyntaxError:", "test result: FAILED"))), "")
    detail = job.get("error", job.get("stage", "unknown failure"))
    if diagnostic and diagnostic not in detail:
        detail += ": " + diagnostic
    return f"Code update {job['id']} failed: {detail[:900]}. The previous version is still running. Ask me for update status for details."


def apply_edits(project, edits):
    if not isinstance(edits, list) or not 1 <= len(edits) <= 25:
        raise ValueError("Supply 1–25 literal edits")
    originals = {}
    changes = {}
    for edit in edits:
        if set(edit) - {"path", "find", "replace", "expected_sha256"}:
            raise ValueError("Unknown edit field")
        path = edit.get("path", "")
        if not allowed(path):
            raise ValueError("Edit path is outside supported project source")
        dest = Path(project) / path
        if dest.is_symlink() or any(p.is_symlink() for p in dest.parents):
            raise ValueError("Symlinks are not allowed")
        if path not in originals:
            originals[path] = dest.read_text() if dest.exists() else None
            changes[path] = originals[path] or ""
        original = originals[path]
        if PurePosixPath(path).parts[0] == "migrations" and original is not None and edit.get("replace") != edit.get("find"):
            raise ValueError("Existing migrations are immutable; add a backward-compatible migration instead")
        if original is not None:
            expected = hashlib.sha256(original.encode()).hexdigest()
            if edit.get("expected_sha256") != expected:
                raise ValueError("Source changed or expected_sha256 is missing; read the file again")
        elif edit.get("expected_sha256"):
            raise ValueError("A new file must not have an expected hash")
        find, replace = edit.get("find"), edit.get("replace")
        if not isinstance(find, str) or not isinstance(replace, str):
            raise ValueError("find and replace must be strings")
        if not find:
            if original is not None or changes[path]:
                raise ValueError("Empty find is only valid when creating a file")
            changes[path] = replace
        else:
            if changes[path].count(find) != 1:
                raise ValueError("find must match exactly once; include more surrounding text")
            changes[path] = changes[path].replace(find, replace, 1)
    if all(content == (originals[path] or "") for path, content in changes.items()):
        raise ValueError("The requested edits make no changes")
    diff = ""
    for path, content in changes.items():
        dest = Path(project) / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content)
        diff += "".join(difflib.unified_diff((originals[path] or "").splitlines(True), content.splitlines(True), fromfile=path, tofile=path))
    return diff


class Worker:
    def __init__(self, state, updates, seed, policy, token):
        if len(token) < 32:
            raise ValueError("Updater token must contain at least 32 characters")
        self.state, self.updates, self.seed = Path(state), Path(updates), Path(seed)
        self.policy, self.token = Path(policy), token
        self.lock = threading.RLock()
        self.state.mkdir(parents=True, exist_ok=True)
        (self.updates / "status").mkdir(parents=True, exist_ok=True)
        self.current = self.state / "project"
        self.journal = self.state / "source-transition.json"
        if self.journal.exists():
            transition = json.loads(self.journal.read_text())
            self._finish_transition(transition["job_id"], transition["ready"])
        self.seed_hash = digest(self.seed)
        marker = self.state / "seed.txt"
        if not marker.exists() or marker.read_text() != self.seed_hash:
            if self.current.exists():
                self.current.rename(self.state / ("before-image-" + uuid.uuid4().hex))
            copy_project(self.seed, self.current)
            marker.write_text(self.seed_hash)
            (self.updates / "active.json").unlink(missing_ok=True)
            # Supervisors only launch releases built from their own image, so
            # every earlier release is now unreachable.
            self.delete_releases([p.name for p in (self.updates / "releases").glob("*")])
        self.busy = None
        for record in (self.updates / "status").glob("*.json"):
            job = json.loads(record.read_text())
            if job["status"] == "activating" and job.get("seed") == self.seed_hash:
                self.busy = job["id"]
            elif job["status"] not in TERMINAL:
                job.update(status="failed", error="Build interrupted by worker restart")
                self.save(job)

    def save(self, job):
        atomic_json(self.updates / "status" / (job["id"] + ".json"), job)

    def delete_releases(self, job_ids):
        """Delete release directories, never the one active.json points to."""
        active = self.updates / "active.json"
        live = json.loads(active.read_text()).get("job_id") if active.exists() else None
        for job_id in job_ids:
            release = self.updates / "releases" / job_id
            if job_id != live and JOB_ID.fullmatch(job_id) and release.is_dir() and not release.is_symlink():
                shutil.rmtree(release, ignore_errors=True)

    def prune_releases(self, keep=3):
        """Keep the active release and its newest rollback targets; delete the rest."""
        kept = []
        active = self.updates / "active.json"
        entry = json.loads(active.read_text()) if active.exists() else None
        while entry and len(kept) < keep and entry.get("job_id") not in kept:
            kept.append(entry["job_id"])
            entry = self.job(entry["job_id"]).get("previous")
        self.delete_releases([p.name for p in (self.updates / "releases").glob("*") if p.name not in kept])

    def job(self, job_id):
        if not JOB_ID.fullmatch(job_id):
            raise ValueError("Invalid job ID")
        path = self.updates / "status" / (job_id + ".json")
        if not path.exists():
            raise ValueError("Update job not found")
        return json.loads(path.read_text())

    def jobs(self):
        self.expire_repair()
        jobs = [json.loads(p.read_text()) for p in (self.updates / "status").glob("*.json")]
        return sorted(jobs, key=lambda j: j["created"], reverse=True)[:10]

    def expire_repair(self):
        with self.lock:
            if not self.busy:
                return
            job = self.job(self.busy)
            if job["status"] in {"needs_repair", "repairing"} and time.time() > job["repair_deadline"]:
                job.update(status="failed", error="Automatic repair timed out; the working version was preserved")
                self.save(job)
                self.busy = None

    def pending_repair(self):
        self.expire_repair()
        with self.lock:
            if self.busy:
                job = self.job(self.busy)
                if job["status"] == "needs_repair":
                    return {"job": {key: job[key] for key in ("id", "owner_id", "channel_id", "repair_attempts")}}
            return {"job": None}

    def repair_job(self, job_id, request, status):
        if not isinstance(request.get("owner_id"), str) or request["owner_id"] not in OWNERS:
            raise PermissionError("Only the bot owner may repair code")
        job = self.job(job_id)
        if (self.busy != job_id or job["status"] != status or job.get("owner_id") != request.get("owner_id")
                or request.get("channel_id") != job["channel_id"] or type(request.get("attempt")) is not int
                or request["attempt"] != job.get("repair_attempts") or time.time() > job.get("repair_deadline", 0)):
            raise ValueError("Repair state changed or expired; do not repeat the request")
        return job

    def claim_repair(self, job_id, request):
        with self.lock:
            if set(request) != {"owner_id", "channel_id", "attempt"}:
                raise ValueError("Invalid repair claim fields")
            job = self.repair_job(job_id, request, "needs_repair")
            if job["repair_attempts"] >= MAX_REPAIRS:
                raise ValueError("Automatic repair limit reached")
            job.update(status="repairing", repair_attempts=job["repair_attempts"] + 1,
                       repair_deadline=time.time() + REPAIR_TIMEOUT, stage="automatic source repair")
            self.save(job)
            result={key: job[key] for key in ("id", "owner_id", "channel_id", "instruction", "repair_attempts", "failed_stage", "log_tail", "diff")}
            result['compiler_diagnostics']=job.get('compiler_diagnostics', [])
            result['rust_guidance']=[
                'Use read_rust_reference before choosing SDK methods. GuildId has to_guild_cached, not info or to_guild.',
                'Never retain CacheRef, DashMap or parking_lot guards across await, including a match scrutinee in a fallback branch. First map the reference to owned data in a separate synchronous scope, then await.',
                'Guild.member_count is u64. Cached counts already include the joining member before GuildMemberAddition. Do not add one again. PartialGuild.approximate_member_count requires a count-aware HTTP request and may still be missing; never invent zero.',
                'cargo check covers the binary and test targets as well as the library. Preserve Send on the Poise event-handler future and fix all compiler suggestions before submitting.'
            ]
            result['sdk_references']=[]
            if any(word in job.get('log_tail','') for word in ('GuildId','PartialGuild','member_count','CacheRef')):
                for path,search in [('src/model/guild/guild_id.rs','to_guild_cached'),('src/model/guild/guild_id.rs','to_partial_guild_with_counts'),('src/model/guild/mod.rs','pub member_count:')]:
                    try:
                        result['sdk_references'].append(self.rust_reference({'package':['serenity'],'path':[path],'search':[search]},job_id))
                    except (OSError,ValueError):
                        # Reference lookup is supplementary. Never turn a missing
                        # cached dependency into a lost or replayed repair claim.
                        pass
            return result

    def candidate_source(self, job_id, query):
        self.expire_repair()
        with self.lock:
            job = self.job(job_id)
            if self.busy != job_id or job["status"] != "repairing":
                raise ValueError("This candidate is not awaiting a claimed repair")
            return self.read_source(self.state / "jobs" / job_id / "project", query)

    def rust_reference(self, query, job_id=None):
        with self.lock:
            root = self.current
            if job_id is not None:
                job = self.job(job_id)
                if self.busy != job_id or job["status"] != "repairing":
                    raise ValueError("This candidate is not awaiting a claimed repair")
                root = self.state / "jobs" / job_id / "project"
            package = query.get("package", [None])[0]
            if package not in {"serenity", "poise"}:
                raise ValueError("Only installed Serenity and Poise references can be read")
            locked = tomllib.loads((root / "Cargo.lock").read_text())
            versions = {p["version"] for p in locked.get("package", []) if p["name"] == package}
            if len(versions) != 1:
                raise ValueError("The dependency is absent or has multiple locked versions")
            version = versions.pop()
            if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+[A-Za-z0-9.+-]*", version):
                raise ValueError("Invalid locked dependency version")
            registry = Path(os.environ.get("CARGO_HOME", "/usr/local/cargo")) / "registry" / "src"
            roots = sorted(p for p in registry.glob("*/" + package + "-" + version) if p.is_dir() and not p.is_symlink())
            if not roots:
                raise ValueError("The locked dependency source is not cached; do not guess its API")
            path = query.get("path", [None])[0]
            if path is not None and (not allowed(path) or (path != "Cargo.toml" and not (path.startswith("src/") and path.endswith(".rs")))):
                raise ValueError("Read a Rust source file or Cargo.toml within the selected dependency")
            result = self.read_source(roots[0], query)
            if path is None:
                result["files"] = [f for f in result["files"] if f["path"].startswith("src/") and f["path"].endswith(".rs")]
            return dict(result, package=package, version=version, reference_only=True)

    def submit_repair(self, job_id, request):
        with self.lock:
            job = self.repair_job(job_id, request, "repairing")
            if set(request) != {"owner_id", "channel_id", "attempt", "edits"}:
                raise ValueError("Invalid repair request fields")
            if digest(self.current) != job["base_hash"]:
                raise ValueError("Live source changed; the candidate cannot replace a newer version")
            project = self.state / "jobs" / job_id / "project"
            apply_edits(project, request["edits"])
            diff = project_diff(self.current, project)
            (project.parent / "change.diff").write_text(diff)
            job.update(status="queued", stage="checking repaired source", diff=diff[:24000])
            job.pop("error", None)
            self.save(job)
            threading.Thread(target=self.build, args=(job_id,), daemon=True).start()
            return {"id": job_id, "status": "queued", "repair_attempts": job["repair_attempts"]}

    def fail_repair(self, job_id, request):
        with self.lock:
            if set(request) != {"owner_id", "channel_id", "attempt", "reason"}:
                raise ValueError("Invalid repair failure fields")
            job = self.repair_job(job_id, request, "repairing")
            reason = request.get("reason")
            if not isinstance(reason, str) or not 1 <= len(reason) <= 4000:
                raise ValueError("Describe why the repair stopped")
            job.update(status="failed", error="Automatic repair stopped: " + reason)
            self.save(job)
            self.busy = None
            return {"id": job_id, "status": "failed"}

    def read_diff(self, job_id, query):
        job = self.job(job_id)
        path = self.state / "jobs" / job_id / "change.diff"
        if not path.is_file():
            raise ValueError("The complete historical diff is unavailable; its status preview is not a complete source snapshot")
        start = int(query.get("start_line", ["1"])[0])
        column = int(query.get("start_column", ["1"])[0])
        count = int(query.get("line_count", ["100"])[0])
        if start < 1 or column < 1 or not 1 <= count <= 200:
            raise ValueError("Use positive line/column positions and 1–200 diff lines")
        lines = path.read_text().splitlines(keepends=True)
        excerpt, used, next_line, next_column = [], 0, None, None
        for index in range(start - 1, min(len(lines), start - 1 + count)):
            line = lines[index]
            offset = column - 1 if index == start - 1 else 0
            if offset > len(line):
                raise ValueError("Diff column exceeds the selected line")
            for position in range(offset, len(line)):
                character = line[position]
                size = len(character.encode())
                if used + size > 14000:
                    next_line, next_column = index + 1, position + 1
                    break
                excerpt.append(character)
                used += size
            if next_line is not None:
                break
            if index + 1 < len(lines):
                next_line, next_column = index + 2, 1
                if index + 1 < min(len(lines), start - 1 + count):
                    next_line, next_column = None, None
        return {"diff_excerpt":"".join(excerpt), "diff_start_line":start, "diff_start_column":column, "diff_total_lines":len(lines), "next_line":next_line, "next_column":next_column, "complete_diff":True, "id":job["id"]}

    def source(self, query):
        with self.lock:
            return self.read_source(self.current, query)

    def read_source(self, root, query):
        path = query.get("path", [None])[0]
        if path is None:
            return {"files": [{"path":p.relative_to(root).as_posix(), "sha256":hashlib.sha256(p.read_bytes()).hexdigest()} for p in project_files(root)]}
        if not allowed(path):
            raise ValueError("Only supported Rust project files can be read")
        dest = root / path
        if not dest.is_file() or dest.is_symlink():
            raise ValueError("Source file not found")
        text = dest.read_text()
        start = int(query.get("start_line", ["1"])[0])
        count = int(query.get("line_count", ["160"])[0])
        if start < 1 or not 1 <= count <= 200:
            raise ValueError("Use a positive start line and 1–200 lines")
        lines = text.splitlines(True)
        search = query.get("search", [None])[0]
        if search:
            matches = [{"line":i+1,"text":line.rstrip()} for i,line in enumerate(lines) if search in line][:40]
            return {"path":path,"sha256":hashlib.sha256(text.encode()).hexdigest(),"matches":matches,"total_lines":len(lines)}
        return {"path":path,"sha256":hashlib.sha256(text.encode()).hexdigest(),"start_line":start,"total_lines":len(lines),"content":"".join(lines[start-1:start-1+count])}

    def submit(self, request):
        if not isinstance(request.get("owner_id"), str) or request["owner_id"] not in OWNERS:
            raise PermissionError("Only the bot owner may update code")
        if set(request) != {"owner_id", "channel_id", "instruction", "edits"}:
            raise ValueError("Invalid update request fields")
        if not str(request["channel_id"]).isdigit():
            raise ValueError("Invalid reply channel")
        if not isinstance(request["instruction"], str) or not 1 <= len(request["instruction"]) <= 4000:
            raise ValueError("Describe the requested update")
        with self.lock:
            if self.busy:
                raise ValueError("An update is already running; inspect its status first")
            job_id = uuid.uuid4().hex
            project = self.state / "jobs" / job_id / "project"
            copy_project(self.current, project)
            try:
                diff = apply_edits(project, request["edits"])
            except Exception:
                shutil.rmtree(project.parent, ignore_errors=True)
                raise
            (project.parent / "change.diff").write_text(diff)
            job = {"id":job_id,"status":"queued","created":time.time(),"owner_id":request["owner_id"],"channel_id":request["channel_id"],"instruction":request["instruction"],"base_hash":digest(self.current),"repair_attempts":0,"seed":self.seed_hash,"stage":"queued","notified":False,"diff":diff[:24000]}
            self.busy = job_id
            self.save(job)
            threading.Thread(target=self.build, args=(job_id,), daemon=True).start()
            return job

    def build(self, job_id):
        job = self.job(job_id)
        project = self.state / "jobs" / job_id / "project"
        log = project.parent / "build.log"
        attempt_start = 0
        try:
            env = {key:os.environ[key] for key in ("PATH","RUSTUP_HOME","CARGO_HOME","CARGO_TARGET_DIR","HOME") if key in os.environ}
            env.update(CARGO_BUILD_JOBS="2", CARGO_INCREMENTAL="0", RUST_BACKTRACE="0")
            commands = [("format",["cargo","fmt"]),("compile",["cargo","check","--locked","--all-targets","--message-format=json"]),("protected policy",["cargo","test","--locked","--test","botai_deployment_policy"]),("tests",["cargo","test","--locked"]),("clippy",["cargo","clippy","--locked","--all-targets","--","-D","warnings"]),("release",["cargo","build","--release","--locked","--bin","botai"])]
            with log.open("ab") as output:
                output.write(f"\n=== Build attempt {job.get('repair_attempts', 0) + 1} ===\n".encode())
                output.flush()
                attempt_start = output.tell()
                for stage, command in commands:
                    job.update(status="building",stage=stage)
                    self.save(job)
                    manifest = project / "Cargo.toml"
                    original = manifest.read_text() if stage == "protected policy" else None
                    try:
                        if original is not None:
                            manifest.write_text(protected_manifest(original, self.policy))
                        proc = subprocess.Popen(command,cwd=project,env=env,stdout=output,stderr=subprocess.STDOUT,start_new_session=True)
                        try:
                            code = proc.wait(timeout=1200)
                        except subprocess.TimeoutExpired:
                            os.killpg(proc.pid,signal.SIGKILL)
                            proc.wait()
                            raise ValueError(stage + " timed out")
                    finally:
                        if original is not None:
                            manifest.write_text(original)
                    if code:
                        if code < 0:
                            raise ValueError(stage + " was terminated by signal " + str(-code))
                        raise CheckFailed(stage + " failed")
            release = self.updates / "releases" / job_id
            release.mkdir(parents=True,exist_ok=True)
            target = Path(env.get("CARGO_TARGET_DIR",project / "target")) / "release" / "botai"
            shutil.copy2(target,release / "botai")
            (release / "botai").chmod(0o755)
            with self.lock:
                if digest(self.current) != job["base_hash"]:
                    raise ValueError("Live source changed during the build; refusing stale activation")
                diff = project_diff(self.current, project)
                (project.parent / "change.diff").write_text(diff)
                job["diff"] = diff[:24000]
                for key in ("error", "log_tail", "failed_stage", "repair_deadline", "compiler_diagnostics"):
                    job.pop(key, None)
                active = self.updates / "active.json"
                job["previous"] = json.loads(active.read_text()) if active.exists() else None
                job.update(status="activating",stage="waiting for Discord readiness")
                self.save(job)
                atomic_json(active,{"job_id":job_id,"seed":self.seed_hash,"binary":"releases/"+job_id+"/botai"})
        except Exception as error:
            job.update(status="failed",error=str(error),stage=job.get("stage","build"))
            if log.exists():
                job['compiler_diagnostics'],job['log_tail']=compiler_feedback(log, attempt_start)
            with self.lock:
                if isinstance(error, CheckFailed) and job.get("repair_attempts", 0) < MAX_REPAIRS:
                    job.update(status="needs_repair",failed_stage=job["stage"],repair_deadline=time.time() + REPAIR_TIMEOUT)
                self.save(job)
                if job["status"] == "failed":
                    self.busy = None
                try:
                    # A binary copied before a late failure can never be activated.
                    self.delete_releases([job_id])
                except (OSError, ValueError):
                    pass

    def outcome(self, job_id, ready):
        with self.lock:
            job = self.job(job_id)
            if job["status"] in TERMINAL and (ready or job["status"] != "succeeded"):
                return job
            if job["status"] not in {"activating","succeeded"}:
                raise ValueError("This job is not awaiting activation")
            atomic_json(self.journal, {"job_id":job_id,"ready":ready})
            job = self._finish_transition(job_id, ready)
            self.busy = None
            if job["status"] == "succeeded":
                try:
                    self.prune_releases()
                except (OSError, ValueError, TypeError):
                    pass  # Housekeeping must never fail an acknowledged activation.
            return job

    def _finish_transition(self, job_id, ready):
        job = self.job(job_id)
        backup = self.state / ("before-" + job_id)
        candidate = self.state / "jobs" / job_id / "project"
        failed = self.state / ("failed-" + job_id)
        if ready:
            if candidate.exists():
                if self.current.exists():
                    if backup.exists():
                        raise ValueError("Ambiguous source transition; refusing to overwrite its backup")
                    self.current.rename(backup)
                candidate.rename(self.current)
                fsync_dir(candidate.parent)
            elif not (self.current.exists() and backup.exists()):
                raise ValueError("Activation source is incomplete; preserved transition journal for recovery")
            job.update(status="succeeded",stage="live")
        else:
            if backup.exists():
                if self.current.exists():
                    if failed.exists():
                        raise ValueError("Ambiguous rollback source; refusing to overwrite its snapshot")
                    self.current.rename(failed)
                backup.rename(self.current)
            previous = job.get("previous")
            if previous:
                atomic_json(self.updates / "active.json",previous)
            else:
                (self.updates / "active.json").unlink(missing_ok=True)
                fsync_dir(self.updates)
            job.update(status="rolled_back",stage="startup failed; previous version restored")
        fsync_dir(self.state)
        self.save(job)
        self.journal.unlink(missing_ok=True)
        fsync_dir(self.state)
        return job


def serve(worker):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def respond(self, status, value):
            body = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type","application/json")
            self.send_header("Content-Length",str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            self.handle_request()

        def do_POST(self):
            self.handle_request()

        def handle_request(self):
            url = urllib.parse.urlparse(self.path)
            if url.path == "/health" and self.command == "GET":
                worker.expire_repair()
                return self.respond(200,{"ready":True})
            if not hmac.compare_digest(self.headers.get("Authorization",""),"Bearer "+worker.token):
                return self.respond(403,{"error":"Unauthorized updater request"})
            try:
                if self.command == "GET":
                    if url.path == "/source":
                        return self.respond(200,worker.source(urllib.parse.parse_qs(url.query)))
                    if url.path == "/reference":
                        return self.respond(200,worker.rust_reference(urllib.parse.parse_qs(url.query)))
                    if url.path == "/jobs":
                        return self.respond(200,{"jobs":worker.jobs()})
                    if url.path == "/repairs":
                        return self.respond(200,worker.pending_repair())
                    if url.path.startswith("/jobs/"):
                        if url.path.endswith("/reference"):
                            return self.respond(200,worker.rust_reference(urllib.parse.parse_qs(url.query),url.path[6:-10]))
                        if url.path.endswith("/source"):
                            return self.respond(200,worker.candidate_source(url.path[6:-7],urllib.parse.parse_qs(url.query)))
                        if url.path.endswith("/diff"):
                            return self.respond(200,worker.read_diff(url.path[6:-5],urllib.parse.parse_qs(url.query)))
                        return self.respond(200,worker.job(url.path[6:]))
                length = int(self.headers.get("Content-Length","0"))
                if not 0 < length <= 256000:
                    raise ValueError("Request size must be 1–256000 bytes")
                body = json.loads(self.rfile.read(length))
                match = re.fullmatch(r"/jobs/([0-9a-f]{32})/repair/(claim|submit|fail)", url.path)
                if match:
                    action = {"claim":worker.claim_repair,"submit":worker.submit_repair,"fail":worker.fail_repair}[match[2]]
                    return self.respond(200,action(match[1],body))
                if url.path == "/jobs":
                    return self.respond(202,worker.submit(body))
                if url.path.startswith("/outcome/"):
                    if type(body.get("ready")) is not bool:
                        raise ValueError("ready must be a boolean")
                    return self.respond(200,worker.outcome(url.path[9:],body["ready"]))
                if url.path.startswith("/notified/"):
                    with worker.lock:
                        job = worker.job(url.path[10:])
                        if body.get("delivery","sent") not in {"sent","unknown"}:
                            raise ValueError("Invalid notification delivery status")
                        job["notification_delivery"] = body.get("delivery","sent")
                        job["notified"] = True
                        worker.save(job)
                    return self.respond(200,{"ok":True})
                raise ValueError("Unknown updater route")
            except PermissionError as error:
                self.respond(403,{"error":str(error)})
            except (ValueError,KeyError,TypeError,OSError) as error:
                self.respond(400,{"error":str(error)})
    server = http.server.ThreadingHTTPServer(("0.0.0.0",8787),Handler)
    server.daemon_threads = True
    server.serve_forever()


def authenticated_post(endpoint, token, path, body):
    request = urllib.request.Request(endpoint+path,data=json.dumps(body).encode(),headers={"Authorization":"Bearer "+token,"Content-Type":"application/json"})
    with urllib.request.urlopen(request,timeout=15) as response:
        return json.load(response)


def launch_candidate(start, candidate, fallback, failed):
    try:
        return start(candidate), True
    except OSError:
        failed()
        return start(fallback), False


def supervise(updates, seed):
    updates = Path(updates)
    seed_hash = digest(Path(seed))
    endpoint = os.environ["BOTAI_UPDATER_URL"].rstrip("/")
    token = os.environ["BOTAI_UPDATER_TOKEN"]
    ready_file = Path(os.environ["BOTAI_READY_FILE"])
    base = "/usr/local/bin/botai"
    stopped = False
    child = None
    current = None
    last_good = base
    next_notify = 0
    pending_ack = None
    next_ack = 0
    rejected = set()
    deliveries_path = Path(os.environ.get("BOTAI_NOTIFICATION_STATE", "/app/data/update-notifications.json"))
    deliveries = json.loads(deliveries_path.read_text()) if deliveries_path.exists() else {}

    def stop(*_):
        nonlocal stopped
        stopped = True

    def stop_child():
        if child and child.poll() is None:
            child.send_signal(signal.SIGINT)
            try:
                child.wait(timeout=25)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()

    def start(binary):
        ready_file.unlink(missing_ok=True)
        return subprocess.Popen([str(binary)],env=os.environ.copy())

    def report(job_id, ready):
        for _ in range(4):
            try:
                authenticated_post(endpoint,token,"/outcome/"+job_id,{"ready":ready})
                return True
            except (OSError,ValueError):
                time.sleep(2)
        print("Could not acknowledge updater activation",flush=True)
        return False

    signal.signal(signal.SIGINT,stop)
    signal.signal(signal.SIGTERM,stop)
    child = start(base)
    try:
        while not stopped:
            active = updates / "active.json"
            desired = json.loads(active.read_text()) if active.exists() else None
            if desired and desired.get("seed") == seed_hash and desired.get("job_id") != current and desired.get("job_id") not in rejected:
                job_id = desired["job_id"]
                if not JOB_ID.fullmatch(job_id) or desired.get("binary") != "releases/"+job_id+"/botai":
                    raise ValueError("Invalid activation manifest")
                candidate = updates / desired["binary"]
                previous = current
                stop_child()
                child, launched = launch_candidate(start,candidate,last_good,lambda:report(job_id,False))
                if not launched:
                    rejected.add(job_id)
                    pending_ack = (job_id, False)
                    current = previous
                    continue
                deadline = time.monotonic()+90
                while not stopped and child.poll() is None and not ready_file.exists() and time.monotonic()<deadline:
                    time.sleep(0.5)
                if stopped:
                    # Shutdown is not a failed activation: active.json still names
                    # this job, so the next start retries it.
                    break
                if child.poll() is None and ready_file.exists():
                    current = job_id
                    last_good = candidate
                    if not report(job_id,True):
                        pending_ack = (job_id, True)
                else:
                    stop_child()
                    rejected.add(job_id)
                    if not report(job_id,False): pending_ack = (job_id, False)
                    child = start(last_good)
                    current = previous
            if pending_ack and time.monotonic() >= next_ack:
                next_ack = time.monotonic() + 15
                if report(*pending_ack): pending_ack = None
            if child.poll() is not None and not stopped:
                raise RuntimeError("Bot process exited; Docker will restart the service")
            if time.monotonic() >= next_notify:
                next_notify = time.monotonic()+15
                for path in sorted((updates / "status").glob("*.json")):
                    job = json.loads(path.read_text())
                    if job["status"] not in TERMINAL or job.get("notified"):
                        continue
                    try:
                        delivery = deliveries.get(job["id"])
                        if delivery is None:
                            # Commit intent BEFORE posting. A crash or lost response
                            # must never cause this Discord mutation to be repeated.
                            deliveries[job["id"]] = "attempting"
                            atomic_json(deliveries_path, deliveries)
                            try:
                                if job.get("channel_id") != "0":
                                    content = notification(job)
                                    request = urllib.request.Request("https://discord.com/api/v10/channels/"+job["channel_id"]+"/messages",data=json.dumps({"content":content,"allowed_mentions":{"parse":[]}}).encode(),headers={"Authorization":"Bot "+os.environ["DISCORD_TOKEN"],"Content-Type":"application/json","User-Agent":"botai-update-status/0.2"})
                                    with urllib.request.urlopen(request,timeout=15): pass
                                deliveries[job["id"]] = "sent"
                            except (OSError,ValueError):
                                deliveries[job["id"]] = "unknown"
                            atomic_json(deliveries_path, deliveries)
                        delivery = deliveries[job["id"]]
                        if delivery == "attempting":
                            delivery = "unknown"
                            deliveries[job["id"]] = delivery
                            atomic_json(deliveries_path, deliveries)
                        authenticated_post(endpoint,token,"/notified/"+job["id"],{"delivery":delivery})
                    except (OSError,ValueError):
                        pass
            time.sleep(1)
    finally:
        stop_child()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("mode",choices=["worker","supervise"])
    args = parser.parse_args()
    if args.mode == "worker":
        if not OWNERS or not all(owner.isdigit() for owner in OWNERS):
            raise SystemExit("Set OWNER_IDS to one or more Discord user IDs separated by commas")
        serve(Worker("/state","/updates","/build","/opt/policy_checks.rs",os.environ["BOTAI_UPDATER_TOKEN"]))
    else:
        supervise("/app/updates","/opt/source")
