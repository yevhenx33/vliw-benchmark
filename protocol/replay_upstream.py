"""Run the unchanged upstream tests against the frozen exported program.

This fixture never imports the candidate. Its deterministic seeds identify a
separate verification configuration; the original unmodified test is also run.
"""
import hashlib
import json
import random
import runpy
import sys
import types
import unittest
from pathlib import Path

program_path = Path('/input/program.json')
program_bytes = program_path.read_bytes()
program = json.loads(program_bytes)
sys.path.insert(0, '/stage/tests')
from frozen_problem import DebugInfo  # trusted fixture from the frozen challenge

candidate = types.ModuleType('perf_takehome')
class KernelBuilder:
    def build_kernel(self, forest_height, n_nodes, batch_size, rounds):
        if (forest_height, n_nodes, batch_size, rounds) != (10, 2047, 256, 16):
            raise ValueError('unexpected upstream test parameters')
        self.instrs = program
    def debug_info(self):
        return DebugInfo({})
candidate.KernelBuilder = KernelBuilder
sys.modules['perf_takehome'] = candidate

namespace = runpy.run_path('/stage/tests/submission_tests.py', run_name='trusted_upstream_replay')
original = namespace['do_kernel_test']
generator = random.Random(20261027)
rows = []
def measured(*args):
    seed = generator.getrandbits(64)
    random.seed(seed)
    cycles = original(*args)
    rows.append({'seed': seed, 'cycles': cycles})
    return cycles
namespace['CorrectnessTests'].test_kernel_correctness.__globals__['do_kernel_test'] = measured
suite = unittest.defaultTestLoader.loadTestsFromTestCase(namespace['CorrectnessTests'])
result = unittest.TextTestRunner().run(suite)
if not result.wasSuccessful() or len(rows) != 8:
    raise SystemExit('upstream replay did not pass exactly eight cases')
Path('/output/result.json').write_text(json.dumps({
    'version': 'upstream-program-replay/1',
    'program_sha256': hashlib.sha256(program_bytes).hexdigest(),
    'cases': rows,
}, indent=2))
