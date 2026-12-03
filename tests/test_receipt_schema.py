"""Shape tests only: protocol conformance requires the independent acceptance suite."""
import copy
import json
import unittest
from datetime import datetime
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker

SCHEMA = json.loads((Path(__file__).resolve().parents[1] / 'schemas/solo-receipt-v1.schema.json').read_text())
H = 'a' * 64
FORMATS = FormatChecker()

@FORMATS.checks('date-time')
def valid_datetime(value):
    if not isinstance(value, str):
        return True
    try:
        datetime.fromisoformat(value.replace('Z', '+00:00'))
        return True
    except (TypeError, ValueError):
        return False

def example():
    return {
        'schema_version': '1.0.0', 'protocol': 'solo-vliw/1.0.0',
        'identity': {'campaign_id': 'campaign', 'cell_id': 'cell', 'attempt_id': 'attempt',
                     'revision': 1, 'supersedes_sha256': None, 'replacement_of': None},
        'inputs': {'plan_sha256': H, 'challenge_id': 'anthropic-vliw', 'challenge_version': '2.0.0',
                   'challenge_sha256': H, 'judge_version': 'v2', 'judge_sha256': H,
                   'prompt_sha256': H, 'environment_sha256': H, 'tool_policy_sha256': H},
        'model': {'requested': 'model', 'provider': 'provider', 'served_model': 'model',
                  'served_revision': 'revision', 'service_tier': None, 'precision': None,
                  'native_effort': 'high', 'adapter': 'adapter', 'adapter_sha256': H,
                  'harness_sha256': H, 'effective_context_sha256': H},
        'execution': {'state': 'completed', 'started_at': '2026-01-01T00:00:00Z',
                      'cutoff_at': '2026-01-01T00:10:00Z', 'budget_seconds': 600,
                      'elapsed_ms': 599000, 'cutoff_overshoot_ms': 0,
                      'selected_source_sha256': H, 'checkpoint_at': '2026-01-01T00:09:00Z',
                      'root_sessions': 1, 'delegations': 0},
        'grading': {'status': 'verified', 'program_sha256': H, 'cases_passed': 17,
                    'cases_total': 17, 'worst_cycles': 1200, 'score_evidence_sha256': H},
        'accounting': {'status': 'exact_equivalent', 'lower_usd': '0.1234567',
                       'upper_usd': '0.1234567', 'rate_snapshot_sha256': H,
                       'usage_evidence_sha256': H, 'billed_usd': None},
        'verdict': {'protocol_status': 'verified', 'comparison_status': 'controlled_eligible', 'reasons': []},
        'evidence': [{'kind': 'plan', 'sha256': H, 'locator': 'private:plan', 'access': 'restricted'}],
    }

class ReceiptShapeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        Draft202012Validator.check_schema(SCHEMA)
        cls.validator = Draft202012Validator(SCHEMA, format_checker=FORMATS)

    def check(self, receipt, valid):
        errors = list(self.validator.iter_errors(receipt))
        self.assertEqual(not errors, valid, [e.message for e in errors])

    def test_complete_example(self):
        self.check(example(), True)

    def test_unfinished_unknown_is_explicit(self):
        r = example()
        r['execution'].update(state='unfinished', started_at=None, cutoff_at=None, elapsed_ms=None,
                              cutoff_overshoot_ms=None, selected_source_sha256=None, checkpoint_at=None,
                              root_sessions=None, delegations=None)
        r['grading'].update(status='unavailable', program_sha256=None, cases_passed=None,
                            cases_total=None, worst_cycles=None, score_evidence_sha256=None)
        r['accounting'].update(status='unknown', lower_usd=None, upper_usd=None,
                               rate_snapshot_sha256=None, usage_evidence_sha256=None)
        r['verdict'].update(protocol_status='unverified', comparison_status='ineligible', reasons=['unfinished'])
        self.check(r, True)

    def test_partial_cost_can_have_no_upper_bound(self):
        r = example()
        r['accounting'].update(status='bounded_equivalent', upper_usd=None)
        self.check(r, True)

    def test_unknown_cannot_be_zero(self):
        r = example()
        r['accounting'].update(status='unknown', lower_usd='0', upper_usd=None)
        self.check(r, False)

    def test_exact_needs_upper_and_evidence(self):
        for key in ('upper_usd', 'rate_snapshot_sha256', 'usage_evidence_sha256'):
            r = example(); r['accounting'][key] = None
            with self.subTest(key=key): self.check(r, False)

    def test_verified_score_needs_selected_artifact_and_grading_fields(self):
        for section, key in [('execution', 'selected_source_sha256'), ('grading', 'program_sha256'),
                             ('grading', 'worst_cycles'), ('grading', 'score_evidence_sha256')]:
            r = example(); r[section][key] = None
            with self.subTest(key=key): self.check(r, False)

    def test_missing_unknown_and_malformed_fields(self):
        for mutate in (
            lambda r: r.pop('evidence'),
            lambda r: r.update(extra='unexpected'),
            lambda r: r.update(schema_version='2.0.0'),
            lambda r: r['inputs'].update(plan_sha256='bad'),
            lambda r: r['execution'].update(started_at='not-a-date'),
            lambda r: r['execution'].update(started_at='2026-02-30T00:00:00Z'),
            lambda r: r['accounting'].update(lower_usd=-1),
            lambda r: r['grading'].update(worst_cycles=-1),
        ):
            r = copy.deepcopy(example()); mutate(r)
            with self.subTest(receipt=r): self.check(r, False)

if __name__ == '__main__':
    unittest.main()
