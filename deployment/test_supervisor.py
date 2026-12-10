"""Fault injection for supervisor readiness and at-most-once Discord notifications."""
import json
import os
from pathlib import Path
import signal
import tempfile
import unittest
from unittest.mock import patch
# The updater reads its owner list at import; test_updater relies on this value.
os.environ["OWNER_IDS"] = "100000000000000001"
import updater


class Child:
    def __init__(self):
        self.returncode = None
    def poll(self):
        return self.returncode
    def send_signal(self, _):
        self.returncode = 0
    def wait(self, **_):
        self.returncode = 0
        return 0
    def kill(self):
        self.returncode = -9


class SupervisorTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.seed = self.root / 'seed'
        self.seed.mkdir()
        (self.seed / 'Cargo.toml').write_text('[package]\nname="botai"\nversion="0.4.0"\n')
        self.updates = self.root / 'updates'
        (self.updates / 'status').mkdir(parents=True)
        self.ready = self.root / 'ready'
        self.ledger = self.root / 'notifications.json'
        self.job_id = 'a' * 32

    def activate(self, job_id):
        updater.atomic_json(self.updates/'active.json', {'seed':updater.digest(self.seed), 'job_id':job_id, 'binary':'releases/'+job_id+'/botai'})

    def run_supervisor(self, loops=20, acknowledge=False, send_error=False, active=False, never_ready=(), stop_while_waiting=False, on_loop=None, on_post=None):
        if active:
            self.activate(self.job_id)
        handlers = {}
        starts = []
        elapsed = [0]
        iterations = [0]
        def start(command, **_):
            starts.append(command[0])
            if not any(str(command[0]).endswith('/releases/'+job_id+'/botai') for job_id in never_ready):
                self.ready.write_text('ready')
            return Child()
        def pause(seconds):
            elapsed[0] += seconds
            if seconds == 0.5 and stop_while_waiting:
                handlers[signal.SIGTERM](None, None)
            if seconds == 1:
                iterations[0] += 1
                if on_loop:
                    on_loop(iterations[0])
                if iterations[0] >= loops:
                    handlers[signal.SIGTERM](None, None)
        def post(endpoint, token, path, body):
            if not acknowledge:
                raise OSError('temporary updater outage')
            if on_post:
                on_post(path, body)
            return {}
        def send(*_, **__):
            if send_error:
                raise OSError('response lost after delivery')
            from contextlib import nullcontext
            return nullcontext()
        env = {'BOTAI_UPDATER_URL':'http://updater:8787','BOTAI_UPDATER_TOKEN':'test-only','BOTAI_READY_FILE':str(self.ready),'BOTAI_NOTIFICATION_STATE':str(self.ledger),'DISCORD_TOKEN':'test-only'}
        with patch.dict(os.environ, env), patch.object(updater.signal, 'signal', side_effect=lambda signum, handler: handlers.__setitem__(signum, handler)), patch.object(updater.subprocess,'Popen',side_effect=start), patch.object(updater.time,'sleep',side_effect=pause), patch.object(updater.time,'monotonic',side_effect=lambda: elapsed[0]), patch.object(updater,'authenticated_post',side_effect=post) as ack, patch.object(updater.urllib.request,'urlopen',side_effect=send) as requests:
            updater.supervise(self.updates,self.seed)
        return starts, requests.call_count, ack.call_count

    def notification_job(self):
        updater.atomic_json(self.updates/'status'/(self.job_id+'.json'), {'id':self.job_id,'status':'failed','channel_id':'123','error':'Compilation failed','notified':False})

    def test_ready_candidate_is_not_restarted_while_acknowledgements_fail(self):
        starts, _, ack = self.run_supervisor(active=True, loops=4)
        self.assertEqual(len(starts),2)
        self.assertTrue(str(starts[1]).endswith('/releases/'+self.job_id+'/botai'))
        self.assertGreater(ack,4)

    def test_shutdown_during_readiness_wait_does_not_roll_back_or_restart(self):
        starts, _, ack = self.run_supervisor(active=True, acknowledge=True, never_ready=[self.job_id], stop_while_waiting=True)
        self.assertEqual(len(starts),2)
        self.assertTrue(str(starts[1]).endswith('/releases/'+self.job_id+'/botai'))
        self.assertEqual(ack,0)

    def test_rollback_does_not_restart_the_previous_job_again(self):
        candidate = 'b' * 32
        outcomes = []
        def on_loop(iteration):
            if iteration == 3:
                self.activate(candidate)
        def on_post(path, body):
            if path.startswith('/outcome/'):
                outcomes.append((path[9:], body['ready']))
                if path[9:] == candidate and not body['ready']:
                    self.activate(self.job_id)
        starts, _, _ = self.run_supervisor(active=True, acknowledge=True, loops=10, never_ready=[candidate], on_loop=on_loop, on_post=on_post)
        self.assertEqual([Path(start).parent.name for start in starts],['bin',self.job_id,candidate,self.job_id])
        self.assertEqual(outcomes,[(self.job_id,True),(candidate,False)])

    def test_notification_post_is_not_repeated_when_worker_ack_fails(self):
        self.notification_job()
        _, posts, ack = self.run_supervisor()
        self.assertEqual(posts,1)
        self.assertGreaterEqual(ack,2)
        self.assertEqual(json.loads(self.ledger.read_text())[self.job_id],'sent')

    def test_lost_response_is_unknown_and_is_not_retried_after_restart(self):
        self.notification_job()
        self.assertEqual(self.run_supervisor(send_error=True)[1],1)
        self.assertEqual(json.loads(self.ledger.read_text())[self.job_id],'unknown')
        self.assertEqual(self.run_supervisor(acknowledge=True)[1],0)

    def test_interrupted_delivery_is_treated_as_unknown(self):
        self.notification_job()
        updater.atomic_json(self.ledger,{self.job_id:'attempting'})
        self.assertEqual(self.run_supervisor(acknowledge=True)[1],0)
        self.assertEqual(json.loads(self.ledger.read_text())[self.job_id],'unknown')
