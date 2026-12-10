import hashlib
import json
import os
import shutil
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch
OWNER = "100000000000000001"
os.environ["OWNER_IDS"] = OWNER
from updater import Worker, allowed, apply_edits, launch_candidate, protected_manifest, atomic_json, notification, compiler_feedback


class ImmediateThread:
    def __init__(self, target, args, **_):
        self.target, self.args = target, args
    def start(self):
        self.target(*self.args)


class CompilerFailure:
    def __init__(self, command, **kwargs):
        kwargs['stdout'].write(b'error[E0609]: no field `member_count` on type `PartialGuild`\n')
    def wait(self, **_):
        return 1


class Success:
    def __init__(self, *_, **__):
        pass
    def wait(self, **_):
        return 0


class UpdaterTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.seed = self.root / "seed"
        self.seed.mkdir()
        (self.seed / "README.md").write_text("Original\n")
        (self.seed / "Cargo.toml").write_text('[package]\nname="botai"\nversion="0.1.0"\nedition="2024"\n')
        self.policy = self.root / "policy.rs"
        self.policy.write_text("// trusted policy\n")
        self.worker = Worker(self.root/"state",self.root/"updates",self.seed,self.policy,"x"*64)
        self.edit = {"path":"README.md","find":"Original","replace":"Updated","expected_sha256":hashlib.sha256(b"Original\n").hexdigest()}

    def request(self):
        return {"owner_id":OWNER,"channel_id":"0","instruction":"Update documentation","edits":[self.edit]}

    def test_paths_hashes_and_unique_matches(self):
        for path in [".env","/etc/passwd","src/../../.env","deployment/updater.py","tests/botai_deployment_policy.rs"]:
            self.assertFalse(allowed(path))
        self.assertTrue(allowed("src/new_feature.rs"))
        self.assertRaises(ValueError,apply_edits,self.worker.current,[dict(self.edit,expected_sha256="wrong")])
        self.assertEqual((self.worker.current/"README.md").read_text(),"Original\n")
        diff=apply_edits(self.worker.current,[self.edit])
        self.assertIn("+Updated",diff)

    def test_symlinks_and_duplicate_matches_are_rejected(self):
        (self.worker.current/"src").symlink_to(self.seed,target_is_directory=True)
        self.assertRaises(ValueError,apply_edits,self.worker.current,[{"path":"src/new.rs","find":"","replace":"unsafe"}])
        (self.worker.current/"README.md").write_text("Original Original\n")
        edit=dict(self.edit,expected_sha256=hashlib.sha256(b"Original Original\n").hexdigest())
        self.assertRaises(ValueError,apply_edits,self.worker.current,[edit])

    def test_only_owner_can_submit(self):
        request=self.request()
        request["owner_id"]="2"
        self.assertRaises(PermissionError,self.worker.submit,request)
        self.assertIsNone(self.worker.busy)

    def test_protected_target_is_explicit_even_when_autodiscovery_is_disabled(self):
        import tomllib
        original='[package]\nname="botai"\nversion="0.1.0"\nautotests=false\n'
        manifest=tomllib.loads(protected_manifest(original,self.policy))
        target=manifest['test'][0]
        self.assertEqual(target['name'],'botai_deployment_policy')
        self.assertEqual(target['path'],str(self.policy.resolve()))
        self.assertTrue(target['harness'] and target['test'])
        for override in ['path="src/fake.rs"','harness=false','required-features=["disabled"]']:
            self.assertRaises(ValueError,protected_manifest,original+'\n[[test]]\nname="botai_deployment_policy"\n'+override,self.policy)
        self.assertFalse(allowed('tests/./botai_deployment_policy.rs'))

    def test_existing_migrations_cannot_be_rewritten(self):
        directory=self.worker.current/'migrations';directory.mkdir()
        file=directory/'0001_core.sql';file.write_text('CREATE TABLE original(id);')
        edit={'path':'migrations/0001_core.sql','find':'original','replace':'renamed','expected_sha256':hashlib.sha256(file.read_bytes()).hexdigest()}
        self.assertRaises(ValueError,apply_edits,self.worker.current,[edit])
        apply_edits(self.worker.current,[{'path':'migrations/0002_additive.sql','find':'','replace':'CREATE TABLE newer(id);'}])

    def transition_fixture(self):
        job_id='b'*32
        candidate=self.worker.state/'jobs'/job_id/'project'
        candidate.mkdir(parents=True)
        (candidate/'README.md').write_text('Candidate\n')
        (candidate/'Cargo.toml').write_text((self.worker.current/'Cargo.toml').read_text())
        job={'id':job_id,'status':'activating','created':0,'channel_id':'0','seed':self.worker.seed_hash,'previous':None}
        self.worker.save(job)
        return job_id,candidate

    def test_crash_between_activation_renames_is_recovered_on_startup(self):
        job_id,candidate=self.transition_fixture()
        atomic_json(self.worker.journal,{'job_id':job_id,'ready':True})
        self.worker.current.rename(self.worker.state/('before-'+job_id))
        restarted=Worker(self.worker.state,self.worker.updates,self.seed,self.policy,'x'*64)
        self.assertEqual((restarted.current/'README.md').read_text(),'Candidate\n')
        self.assertEqual(restarted.job(job_id)['status'],'succeeded')
        self.assertFalse(restarted.journal.exists())
        restarted.outcome(job_id,True)

    def test_crash_after_source_promotion_before_status_save_is_idempotent(self):
        job_id,candidate=self.transition_fixture()
        atomic_json(self.worker.journal,{'job_id':job_id,'ready':True})
        self.worker.current.rename(self.worker.state/('before-'+job_id))
        candidate.rename(self.worker.current)
        restarted=Worker(self.worker.state,self.worker.updates,self.seed,self.policy,'x'*64)
        self.assertEqual(restarted.job(job_id)['status'],'succeeded')
        self.assertEqual((restarted.current/'README.md').read_text(),'Candidate\n')

    def test_crash_between_rollback_renames_restores_previous_source(self):
        job_id,_=self.transition_fixture()
        self.worker.outcome(job_id,True)
        atomic_json(self.worker.journal,{'job_id':job_id,'ready':False})
        self.worker.current.rename(self.worker.state/('failed-'+job_id))
        restarted=Worker(self.worker.state,self.worker.updates,self.seed,self.policy,'x'*64)
        self.assertEqual(restarted.job(job_id)['status'],'rolled_back')
        self.assertEqual((restarted.current/'README.md').read_text(),'Original\n')

    def test_full_historical_diff_pages_include_unicode_and_oversized_lines(self):
        job_id,_=self.transition_fixture()
        full='first\n'+('é😀'*18000)+'\n'+''.join('change '+str(i)+'\n' for i in range(1000))
        (self.worker.state/'jobs'/job_id/'change.diff').write_text(full)
        job=self.worker.job(job_id);job['diff']=full[:24000];self.worker.save(job)
        reconstructed=[];line,column=1,1
        for _ in range(100):
            page=self.worker.read_diff(job_id,{'start_line':[str(line)],'start_column':[str(column)],'line_count':['40']})
            reconstructed.append(page['diff_excerpt'])
            self.assertLessEqual(len(page['diff_excerpt'].encode()),14000)
            self.assertTrue(page['complete_diff'])
            if page['next_line'] is None:break
            self.assertNotEqual((line,column),(page['next_line'],page['next_column']))
            line,column=page['next_line'],page['next_column']
        self.assertEqual(''.join(reconstructed),full)

    def test_policy_stage_restores_candidate_manifest_and_uses_explicit_test_command(self):
        target=self.root/'target'/'release';target.mkdir(parents=True)
        (target/'botai').write_bytes(b'binary')
        original=(self.worker.current/'Cargo.toml').read_text()
        observed=[]
        class Success:
            def __init__(inner,command,**kwargs):
                observed.append(command)
                if '--test' in command:
                    content=(Path(kwargs['cwd'])/'Cargo.toml').read_text()
                    self.assertIn(str(self.policy.resolve()),content)
            def wait(inner,**_):return 0
        with patch('updater.threading.Thread',ImmediateThread),patch('updater.subprocess.Popen',Success),patch.dict(os.environ,{'CARGO_TARGET_DIR':str(target.parent)}):
            job=self.worker.submit(self.request())
        self.assertTrue(any('--test' in command for command in observed))
        self.assertEqual((self.worker.state/'jobs'/job['id']/'project'/'Cargo.toml').read_text(),original)

    def test_unexecutable_candidate_restores_previous_process(self):
        calls=[]
        def start(binary):
            calls.append(binary)
            if binary=='candidate':
                raise OSError('Exec format error')
            return 'running previous version'
        failed=[]
        process,ready=launch_candidate(start,'candidate','previous',lambda:failed.append(True))
        self.assertEqual(process,'running previous version')
        self.assertFalse(ready)
        self.assertEqual(calls,['candidate','previous'])
        self.assertEqual(failed,[True])

    def test_failed_build_preserves_running_source_and_scrubs_environment(self):
        class Failed:
            def __init__(self,*_,**kwargs):
                self.env=kwargs["env"]
                assert "DISCORD_TOKEN" not in self.env
                assert "ANTHROPIC_API_KEY" not in self.env
                assert "BOTAI_UPDATER_TOKEN" not in self.env
            def wait(self,**_):
                return 1
        with patch("updater.threading.Thread",ImmediateThread),patch("updater.subprocess.Popen",Failed),patch.dict(os.environ,{"DISCORD_TOKEN":"secret","ANTHROPIC_API_KEY":"secret","BOTAI_UPDATER_TOKEN":"secret"}):
            job=self.worker.submit(self.request())
        status=self.worker.job(job["id"])
        self.assertEqual(status["status"],"needs_repair")
        self.assertEqual(self.worker.busy,job["id"])
        self.assertEqual((self.worker.current/"README.md").read_text(),"Original\n")
        self.assertFalse((self.worker.updates/"active.json").exists())

    def test_activation_commits_only_after_readiness_and_survives_worker_restart(self):
        target=self.root/"target"/"release"
        target.mkdir(parents=True)
        (target/"botai").write_bytes(b"test binary")
        class Success:
            def __init__(self,*_,**__):
                pass
            def wait(self,**_):
                return 0
        with patch("updater.threading.Thread",ImmediateThread),patch("updater.subprocess.Popen",Success),patch.dict(os.environ,{"CARGO_TARGET_DIR":str(target.parent)}):
            job=self.worker.submit(self.request())
        self.assertEqual(self.worker.job(job["id"])["status"],"activating")
        self.assertEqual((self.worker.current/"README.md").read_text(),"Original\n")
        restarted=Worker(self.worker.state,self.worker.updates,self.seed,self.policy,"x"*64)
        self.assertEqual(restarted.busy,job["id"])
        restarted.outcome(job["id"],True)
        self.assertEqual((restarted.current/"README.md").read_text(),"Updated\n")
        again=Worker(restarted.state,restarted.updates,self.seed,self.policy,"x"*64)
        self.assertEqual((again.current/"README.md").read_text(),"Updated\n")
        self.assertEqual(again.job(job["id"])["status"],"succeeded")
        again.outcome(job["id"],False)
        self.assertEqual((again.current/"README.md").read_text(),"Original\n")
        self.assertEqual(again.job(job["id"])["status"],"rolled_back")

    def test_failed_startup_rolls_back_activation_without_changing_source(self):
        job={"id":"a"*32,"status":"activating","created":0,"channel_id":"0","seed":self.worker.seed_hash,"previous":None}
        self.worker.save(job)
        (self.worker.updates/"active.json").write_text(json.dumps({"job_id":job["id"]}))
        self.worker.outcome(job["id"],False)
        self.assertEqual(self.worker.job(job["id"])["status"],"rolled_back")
        self.assertFalse((self.worker.updates/"active.json").exists())
        self.assertEqual((self.worker.current/"README.md").read_text(),"Original\n")

    def release(self, job_id):
        release=self.worker.updates/'releases'/job_id
        release.mkdir(parents=True,exist_ok=True)
        (release/'botai').write_bytes(b'binary')
        return release

    def releases(self):
        return sorted(p.name for p in (self.worker.updates/'releases').iterdir())

    def test_new_image_deletes_unreachable_releases(self):
        for job_id in ['a'*32,'b'*32]:
            self.release(job_id)
        (self.worker.updates/'releases'/'not-a-job').mkdir()
        atomic_json(self.worker.updates/'active.json',{'job_id':'b'*32,'seed':self.worker.seed_hash,'binary':'releases/'+'b'*32+'/botai'})
        (self.seed/'README.md').write_text('New image\n')
        Worker(self.worker.state,self.worker.updates,self.seed,self.policy,'x'*64)
        self.assertFalse((self.worker.updates/'active.json').exists())
        self.assertEqual(self.releases(),['not-a-job'])

    def test_successful_activation_keeps_active_release_and_rollback_chain(self):
        chain=['1'*32,'2'*32,'3'*32,'4'*32]
        previous=None
        for job_id in chain:
            self.release(job_id)
            self.worker.save({'id':job_id,'status':'succeeded','created':0,'channel_id':'0','seed':self.worker.seed_hash,'previous':previous})
            previous={'job_id':job_id,'seed':self.worker.seed_hash,'binary':'releases/'+job_id+'/botai'}
        self.release('e'*32)
        (self.worker.updates/'releases'/'not-a-job').mkdir()
        job_id,_=self.transition_fixture()
        self.release(job_id)
        job=self.worker.job(job_id);job['previous']=previous;self.worker.save(job)
        atomic_json(self.worker.updates/'active.json',{'job_id':job_id,'seed':self.worker.seed_hash,'binary':'releases/'+job_id+'/botai'})
        self.worker.outcome(job_id,True)
        self.assertEqual(self.releases(),sorted([job_id,'4'*32,'3'*32,'not-a-job']))

    def test_active_release_is_never_deleted(self):
        for job_id in ['a'*32,'b'*32]:
            self.release(job_id)
        atomic_json(self.worker.updates/'active.json',{'job_id':'a'*32,'seed':self.worker.seed_hash,'binary':'releases/'+'a'*32+'/botai'})
        self.worker.prune_releases(keep=0)
        self.worker.delete_releases(['a'*32])
        self.assertEqual(self.releases(),['a'*32])

    def test_build_failure_after_copy_deletes_its_release(self):
        self.release('a'*32)
        target=self.root/'target'/'release';target.mkdir(parents=True)
        (target/'botai').write_bytes(b'binary')
        live=self.worker.current/'README.md'
        class ChangesLiveSource(Success):
            def __init__(inner,command,**_):
                if '--release' in command:
                    live.write_text('Newer live version\n')
        with patch('updater.threading.Thread',ImmediateThread),patch('updater.subprocess.Popen',ChangesLiveSource),patch.dict(os.environ,{'CARGO_TARGET_DIR':str(target.parent)}):
            job=self.worker.submit(self.request())
        self.assertIn('Live source changed',self.worker.job(job['id'])['error'])
        self.assertEqual(self.releases(),['a'*32])

    def rejected_candidate(self):
        with patch('updater.threading.Thread', ImmediateThread), patch('updater.subprocess.Popen', CompilerFailure):
            job = self.worker.submit(self.request())
        return job['id']

    def claim(self, job_id):
        job = self.worker.job(job_id)
        return self.worker.claim_repair(job_id, {'owner_id': OWNER, 'channel_id': '0', 'attempt': job['repair_attempts']})

    def repair_request(self, job_id, replacement):
        source = self.worker.candidate_source(job_id, {'path': ['README.md']})
        return {'owner_id': OWNER, 'channel_id': '0', 'attempt': self.worker.job(job_id)['repair_attempts'],
                'edits': [{'path': 'README.md', 'find': source['content'].strip(), 'replace': replacement, 'expected_sha256': source['sha256']}]}

    def test_compiler_failure_is_claimed_repaired_and_all_checks_rerun_before_activation(self):
        job_id = self.rejected_candidate()
        self.assertEqual(self.worker.pending_repair()['job']['id'], job_id)
        self.assertEqual((self.worker.current/'README.md').read_text(), 'Original\n')
        context = self.claim(job_id)
        self.assertIn('E0609', context['log_tail'])
        self.assertEqual(context['instruction'], 'Update documentation')
        self.assertIsNone(self.worker.pending_repair()['job'])
        request = self.repair_request(job_id, 'Repaired')
        target = self.root/'target'/'release'; target.mkdir(parents=True)
        (target/'botai').write_bytes(b'binary')
        commands = []
        class RecordingSuccess(Success):
            def __init__(inner, command, **kwargs):
                commands.append(command)
        with patch('updater.threading.Thread', ImmediateThread), patch('updater.subprocess.Popen', RecordingSuccess), patch.dict(os.environ, {'CARGO_TARGET_DIR': str(target.parent)}):
            self.worker.submit_repair(job_id, request)
        job = self.worker.job(job_id)
        self.assertEqual(job['status'], 'activating')
        self.assertEqual(len(commands), 6)
        self.assertIn(['cargo', 'check', '--locked', '--all-targets', '--message-format=json'], commands)
        self.assertIn(['cargo', 'test', '--locked', '--test', 'botai_deployment_policy'], commands)
        self.assertIn(['cargo', 'clippy', '--locked', '--all-targets', '--', '-D', 'warnings'], commands)
        self.assertNotIn('error', job)
        self.assertNotIn('log_tail', job)
        self.assertIn('-Original', job['diff'])
        self.assertIn('+Repaired', job['diff'])
        self.assertEqual((self.worker.current/'README.md').read_text(), 'Original\n')
        self.worker.outcome(job_id, True)
        self.assertEqual((self.worker.current/'README.md').read_text(), 'Repaired\n')
        notice = notification(self.worker.job(job_id))
        self.assertIn('is live after 1 automatic repair', notice)
        self.assertIn('send it again', notice)

    def test_repair_limit_stops_repeated_invalid_code_without_changing_live_source(self):
        job_id = self.rejected_candidate()
        for index in range(2):
            self.assertEqual(self.claim(job_id)['repair_attempts'], index + 1)
            request = self.repair_request(job_id, f'Invalid attempt {index + 1}')
            with patch('updater.threading.Thread', ImmediateThread), patch('updater.subprocess.Popen', CompilerFailure):
                self.worker.submit_repair(job_id, request)
        job = self.worker.job(job_id)
        self.assertEqual(job['status'], 'failed')
        self.assertIsNone(self.worker.pending_repair()['job'])
        self.assertIsNone(self.worker.busy)
        self.assertEqual((self.worker.current/'README.md').read_text(), 'Original\n')
        self.assertFalse((self.worker.updates/'active.json').exists())
        self.assertIn('E0609', notification(job))

    def test_claims_bind_owner_channel_and_revision_and_cannot_be_replayed(self):
        job_id = self.rejected_candidate()
        request = {'owner_id': OWNER, 'channel_id': '0', 'attempt': 0}
        for field, value in [('owner_id', '2'), ('channel_id', '55'), ('attempt', 1), ('attempt', False)]:
            self.assertRaises((PermissionError, ValueError), self.worker.claim_repair, job_id, dict(request, **{field: value}))
        self.claim(job_id)
        self.assertRaises(ValueError, self.worker.claim_repair, job_id, request)
        repair = self.repair_request(job_id, 'Fixed')
        self.assertRaises(ValueError, self.worker.submit_repair, job_id, dict(repair, attempt=0))
        with patch('updater.threading.Thread'):
            self.worker.submit_repair(job_id, repair)
        self.assertRaises(ValueError, self.worker.submit_repair, job_id, repair)
        self.assertEqual(self.worker.job(job_id)['status'], 'queued')

    def test_candidate_reads_never_return_live_source_or_credentials(self):
        job_id = self.rejected_candidate()
        self.assertRaises(ValueError, self.worker.candidate_source, job_id, {'path': ['README.md']})
        self.claim(job_id)
        candidate = self.worker.candidate_source(job_id, {'path': ['README.md']})
        self.assertEqual(candidate['content'], 'Updated\n')
        self.assertEqual(self.worker.source({'path': ['README.md']})['content'], 'Original\n')
        self.assertRaises(ValueError, self.worker.candidate_source, job_id, {'path': ['.env']})

    def test_rust_references_follow_locked_versions_and_cannot_read_outside_sdk_sources(self):
        cargo = self.root/'cargo'
        registry = cargo/'registry'/'src'/'registry-id'
        source = registry/'serenity-0.12.4'/'src'/'model'
        source.mkdir(parents=True)
        (source/'guild.rs').write_text('pub approximate_member_count: Option<u64>\n')
        (source/'guild').mkdir()
        (source/'guild'/'guild_id.rs').write_text('pub fn to_guild_cached() {}\npub async fn to_partial_guild_with_counts() {}\n')
        (source/'guild'/'mod.rs').write_text('pub member_count: u64,\n')
        other = registry/'serenity-0.99.0'/'src'; other.mkdir(parents=True)
        (other/'guild.rs').write_text('Wrong version\n')
        (self.worker.current/'Cargo.lock').write_text('[[package]]\nname="serenity"\nversion="0.12.4"\n')
        with patch.dict(os.environ, {'CARGO_HOME': str(cargo)}):
            result = self.worker.rust_reference({'package': ['serenity'], 'path': ['src/model/guild.rs'], 'search': ['approximate_member_count']})
            self.assertEqual(result['version'], '0.12.4')
            self.assertTrue(result['reference_only'])
            self.assertIn('approximate_member_count', result['matches'][0]['text'])
            for package, path in [('other', 'src/model/guild.rs'), ('serenity', '../../secret'), ('serenity', '.env'), ('serenity', '/etc/passwd')]:
                self.assertRaises(ValueError, self.worker.rust_reference, {'package': [package], 'path': [path]})
            job_id = self.rejected_candidate()
            context=self.claim(job_id)
            self.assertEqual(len(context['sdk_references']),3)
            self.assertTrue(all(reference['version']=='0.12.4' for reference in context['sdk_references']))
            result = self.worker.rust_reference({'package': ['serenity']}, job_id)
            self.assertIn('src/model/guild.rs',[file['path'] for file in result['files']])
            self.assertEqual(result['version'], '0.12.4')

    def test_repair_expiration_reports_failure_and_releases_build_lock(self):
        for claimed in [False, True]:
            job_id = self.rejected_candidate()
            if claimed:
                self.claim(job_id)
            job = self.worker.job(job_id); job['repair_deadline'] = 0; self.worker.save(job)
            self.assertIsNone(self.worker.pending_repair()['job'])
            self.assertEqual(self.worker.job(job_id)['status'], 'failed')
            self.assertIsNone(self.worker.busy)
            self.assertFalse((self.worker.updates/'active.json').exists())

    def test_restart_does_not_replay_an_uncertain_claim_or_build(self):
        job_id = self.rejected_candidate()
        self.claim(job_id)
        restarted = Worker(self.worker.state, self.worker.updates, self.seed, self.policy, 'x'*64)
        self.assertIsNone(restarted.pending_repair()['job'])
        self.assertEqual(restarted.job(job_id)['status'], 'failed')
        self.assertEqual((restarted.current/'README.md').read_text(), 'Original\n')

    def test_repair_refuses_to_overwrite_newer_live_source(self):
        job_id = self.rejected_candidate()
        self.claim(job_id)
        request = self.repair_request(job_id, 'Fixed')
        (self.worker.current/'README.md').write_text('Newer live version\n')
        self.assertRaises(ValueError, self.worker.submit_repair, job_id, request)
        self.assertEqual((self.worker.current/'README.md').read_text(), 'Newer live version\n')

    def test_process_launch_failures_are_terminal_and_not_model_repair_requests(self):
        with patch('updater.threading.Thread', ImmediateThread), patch('updater.subprocess.Popen', side_effect=OSError('compiler unavailable')):
            job = self.worker.submit(self.request())
        self.assertEqual(self.worker.job(job['id'])['status'], 'failed')
        self.assertIsNone(self.worker.pending_repair()['job'])

    def test_structured_compiler_feedback_preserves_primary_error_before_long_trait_trace(self):
        log=self.root/'compiler.log'
        message={'reason':'compiler-message','message':{'level':'error','message':'cache guard cannot be sent between threads','code':{'code':'E0277'},'rendered':'error[E0277]: cache guard cannot be sent between threads\n --> src/main.rs:44:47\nhelp: copy owned data before awaiting\n'}}
        log.write_text(json.dumps(message)+'\n'+'long trait trace\n'*3000)
        diagnostics,text=compiler_feedback(log,0)
        self.assertEqual(diagnostics[0]['code'],'E0277')
        self.assertTrue(text.startswith('error[E0277]'))
        self.assertIn('copy owned data before awaiting',text)
        job_id=self.rejected_candidate();context=self.claim(job_id)
        self.assertTrue(any('match scrutinee' in hint for hint in context['rust_guidance']))

    def test_conditional_repair_failure_cannot_cancel_an_accepted_submission(self):
        job_id = self.rejected_candidate()
        self.claim(job_id)
        request = self.repair_request(job_id, 'Fixed')
        with patch('updater.threading.Thread'):
            self.worker.submit_repair(job_id, request)
        self.assertRaises(ValueError, self.worker.fail_repair, job_id, {'owner_id': OWNER, 'channel_id': '0', 'attempt': 1, 'reason': 'response lost'})
        self.assertEqual(self.worker.job(job_id)['status'], 'queued')

    @unittest.skipUnless(shutil.which('cargo'), 'Requires a local Rust toolchain')
    def test_real_compiler_rejection_then_repair_passes_complete_pipeline(self):
        # Exercise actual Cargo, rustfmt, tests, Clippy and a release build on
        # a tiny dependency-free reproduction of the screenshot's API error.
        source = self.seed/'src'; source.mkdir()
        (source/'main.rs').write_text('''
struct PartialGuild { approximate_member_count: Option<u64> }
fn count(guild: &PartialGuild) -> u64 { guild.member_count }
fn main() { assert_eq!(count(&PartialGuild { approximate_member_count: Some(42) }), 42); }
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn preserves_count() { assert_eq!(count(&PartialGuild { approximate_member_count: Some(42) }), 42); }
}
''')
        (self.seed/'Cargo.lock').write_text('version = 4\n[[package]]\nname = "botai"\nversion = "0.1.0"\n')
        self.policy.write_text('#[test] fn protected_gate_runs() { assert!(true); }\n')
        worker = Worker(self.root/'real-state', self.root/'real-updates', self.seed, self.policy, 'x'*64)
        with patch('updater.threading.Thread', ImmediateThread), patch.dict(os.environ, {'CARGO_TARGET_DIR': str(self.root/'real-target')}):
            job = worker.submit(self.request())
            job_id = job['id']
            self.assertEqual(worker.job(job_id)['status'], 'needs_repair')
            self.assertIn('E0609', worker.job(job_id)['log_tail'])
            worker.claim_repair(job_id, {'owner_id': OWNER, 'channel_id': '0', 'attempt': 0})
            candidate = worker.candidate_source(job_id, {'path': ['src/main.rs']})
            worker.submit_repair(job_id, {'owner_id': OWNER, 'channel_id': '0', 'attempt': 1,
                'edits': [{'path': 'src/main.rs', 'find': 'guild.member_count',
                           'replace': 'guild.approximate_member_count.unwrap_or_default()',
                           'expected_sha256': candidate['sha256']}]})
        self.assertEqual(worker.job(job_id)['status'], 'activating', worker.job(job_id).get('log_tail'))
        self.assertTrue((worker.updates/'releases'/job_id/'botai').is_file())
        self.assertIn('guild.member_count', (worker.current/'src/main.rs').read_text())
        worker.outcome(job_id, True)
        self.assertIn('guild.approximate_member_count.unwrap_or_default()', (worker.current/'src/main.rs').read_text())


if __name__=="__main__":
    unittest.main()
