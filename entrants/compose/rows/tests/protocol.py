#!/usr/bin/env python3
"""Direct compose-unit protocol checks; does not substitute for live watch/diff tests."""
import json
import subprocess
import sys
import unittest
from pathlib import Path

BIN = Path(__file__).resolve().parents[1] / 'target/release/rows'
S0 = {'fg': '#cccccc', 'bg': '#111111', 'bold': False, 'dim': False, 'underline': False}
S1 = {'fg': '#ff0000', 'bg': '#222222', 'bold': True, 'dim': False, 'underline': False}


def frame(lines, marks=None, seq=0):
    cells = [list(line) for line in lines]
    width = len(cells[0])
    assert all(len(row) == width for row in cells)
    marks = marks or {}
    styles = []
    for r, row in enumerate(cells):
        styles.append([[c, 1, marks.get((r, c), 0)] for c in range(len(row))])
    return {'seq': seq, 't': seq * 1_000_000, 'cols': width, 'rows': len(cells),
            'cursor': None, 'cells': cells, 'styles': styles, 'style_table': [S0, S1],
            'objects': [{'id': 1, 'kind': 'box', 'rect': [0, 0, 0, width - 1], 'text': None,
                         'parent': None}, {'id': 2, 'kind': 'text', 'rect': [0, 0, 0, 0],
                                           'text': row[0], 'parent': 1}]}


def request(current, baseline=None, keyframe=False, significant=(), transients=(), animations=(),
            budget=4000, dropped=0):
    return {'type': 'compose', 't': 1_580_000_000, 'keyframe': keyframe,
            'budget_bytes': budget, 'baseline': baseline, 'current': current,
            'significant': significant, 'transients': transients, 'transients_dropped': dropped,
            'animations': animations, 'focus': None, 'settled': True,
            'since_baseline_ns': 1000, 'frames_folded': 3}


def session(reqs, diff='span', style='group'):
    hello = {'type': 'hello', 'protocol': 2, 'slot': 'compose', 'name': 'rows', 'seed': 17,
             'source': 'cells', 'mode': 'replay', 'cols': 8, 'rows': 1,
             'params': {'diff_scope': diff, 'style_scope': style}, 'scratch_dir': '/home/u/s',
             'limits': {'ready_ms': 60000, 'call_ms': 2000, 'budget_bytes': 4000,
                        'keyframe_budget_bytes': 16000, 'min_delivery_ms': 200}}
    msgs = [hello, {'type': 'reset', 'reason': 'start', 't': 0, 'cols': 8, 'rows': 1},
            {'type': 'prime', 'frame': reqs[0]['baseline'] or reqs[0]['current']}] + reqs
    wire = ''.join(json.dumps(m, ensure_ascii=False) + '\n' for m in msgs)
    proc = subprocess.run([str(BIN)], input=wire, text=True, capture_output=True, check=True)
    answers = [json.loads(line) for line in proc.stdout.splitlines()]
    assert len(answers) == len(msgs), proc.stderr
    assert [a['type'] for a in answers[:3]] == ['ready', 'ok', 'ok'], answers[:3]
    return answers[3:], proc.stdout.encode()


class Protocol(unittest.TestCase):
    def test_replaced_and_reverted_transients_even_above_diff_budget(self):
        a = frame(['RUN  '])
        b = frame(['RDY  '], seq=2)
        t = {'rect': [0, 0, 0, 2], 'text': 'ERR', 'from_t': 20_000_000, 'to_t': 40_000_000}
        req = request(b, a, significant=[[0, 0, 0, 2]], transients=[t] * 30, budget=40, dropped=4,
                      animations=[{'rect': [0, 4, 0, 4], 'rate_hz': 4.0, 'since_t': 20_000_000}])
        answers, wire = session([req])
        assert session([req])[1] == wire, 'two process responses differed byte-for-byte'
        items = answers[0]['items']
        self.assertEqual(sum(i['state'] == 'transient' for i in items), 30)
        self.assertTrue(all('ERR' in i['text'] and '20 ns' not in i['text']
                            and '20000000 ns to 40000000 ns' in i['text'] for i in items if i['state'] == 'transient'))
        self.assertTrue(any(i['state'] == 'gone' and 'RUN' in i['text'] for i in items))
        self.assertTrue(any(i['state'] == 'current' and 'RDY' in i['text'] for i in items))
        self.assertTrue(any(i['state'] == 'motion' and '1580000000 ns' in i['text'] for i in items))
        self.assertTrue(any('transients_dropped=4' in i['text'] for i in items))
        self.assertGreater(sum(len(i['text'].encode()) + 1 for i in items), 40)
        reverted = request(a, a, significant=[], transients=[t])
        self.assertEqual([i['state'] for i in session([reverted])[0][0]['items']], ['transient'])
        long_text = 'e\u0301' * 1800
        long_transient = request(frame(['    ', '    ']), transients=[{
            'rect': [0, 0, 1, 3], 'text': long_text, 'from_t': 1, 'to_t': 2}])
        parts = [i for i in session([long_transient])[0][0]['items'] if i['state'] == 'transient']
        self.assertGreater(len(parts), 1)
        self.assertEqual(''.join(i['text'].split('«', 1)[1].split('»', 1)[0] for i in parts), long_text)
        self.assertTrue(all(len(i['text'].encode()) <= 2000 and 'from 1 ns to 2 ns' in i['text'] for i in parts))
        long_transient['transients'][0]['text'] = 'e' + '\u0301' * 2000
        self.assertIn('transient grapheme', session([long_transient])[0][0]['message'])

    def test_span_row_and_style_group_cell_comparisons(self):
        a = frame(['RUN ' + ' ' * 55 + 'END'], marks={})
        b = frame(['RDY ' + ' ' * 55 + 'END'], marks={(0, 0): 1, (0, 1): 1, (0, 2): 1}, seq=1)
        req = request(b, a, significant=[[0, 0, 0, 2]])
        span = session([req], 'span', 'group')[0][0]['items']
        whole = session([req], 'row', 'group')[0][0]['items']
        grouped = [i for i in span if 'effective style' in i['text']]
        per_cell = [i for i in session([req], 'span', 'cell')[0][0]['items'] if 'effective style' in i['text']]
        self.assertEqual(len(grouped), 1)
        self.assertEqual(len(per_cell), 3)
        self.assertIn('fg=#cccccc', grouped[0]['text'])
        self.assertIn('fg=#ff0000', grouped[0]['text'])
        self.assertLess(sum(len(i['text']) for i in span), sum(len(i['text']) for i in whole))
        self.assertEqual([i['rect'] for i in span if i['state'] == 'current' and 'effective' not in i['text']], [[0, 0, 0, 3]])
        blank = request(frame(['   '], {(0, 1): 1}, 1), frame(['   ']), significant=[[0, 1, 0, 1]])
        self.assertTrue(any('blank' in i['text'] and 'effective style' in i['text'] for i in session([blank])[0][0]['items']))
        self.assertEqual(session([dict(blank, keyframe=True, budget_bytes=16000)])[0][0]['items'][0]['state'], 'current')
        # The same effective style with differently ordered per-frame indices is not a restyle.
        reordered = frame(['RUN'], seq=2)
        reordered['style_table'] = [S1, S0]
        reordered['styles'] = [[[0, 3, 1]]]
        unchanged = request(reordered, frame(['RUN']), significant=[[0, 0, 0, 2]])
        self.assertFalse(any('effective style' in i['text'] for i in session([unchanged])[0][0]['items']))

    def test_keyframe_unicode_long_rows_dense_and_infeasibility(self):
        wide = frame(['界  x'])
        wide['cells'][0] = ['界', '', ' ', 'x']
        wide['styles'][0] = [[0, 4, 0]]
        req = request(wide, keyframe=True, budget=16000)
        items = session([req])[0][0]['items']
        self.assertEqual([x['state'] for x in items], ['current'])
        self.assertEqual(items[0]['rect'], [0, 0, 0, 3])
        self.assertIn('界 x', items[0]['text'])
        padded = session([request(frame(['done   ']), keyframe=True)])[0][0]['items']
        self.assertEqual(padded[0]['rect'], [0, 0, 0, 6])
        self.assertIn('done', padded[0]['text'])
        dense = frame(['界' * 240] * 80)
        rows = session([request(dense, keyframe=True, budget=83200)])[0][0]['items']
        self.assertEqual(len(rows), 80)
        self.assertLess(sum(len(i['text'].encode()) for i in rows) + 79, 83200)
        long = frame(['a' * 1000 + ' ' + 'b' * 1000 + ' ' + 'c' * 1000])
        split = session([request(long, keyframe=True, budget=16000)])[0][0]['items']
        self.assertEqual(len(split), 3)
        self.assertIn('b' * 1000, split[1]['text'])
        self.assertIn('c' * 1000, split[2]['text'])
        impossible = frame(['z' * 2001])
        error = session([request(impossible, keyframe=True, budget=16000)])[0][0]
        self.assertEqual(error['type'], 'error')
        self.assertIn('contract infeasibility', error['message'])
        grapheme = frame(['e'])
        grapheme['cells'][0][0] = 'e' + '\u0301' * 2000
        self.assertIn('contract infeasibility', session([request(grapheme, keyframe=True)])[0][0]['message'])
        budget_error = session([request(frame(['é' * 100] * 4), keyframe=True, budget=20)])[0][0]
        self.assertIn('budget', budget_error['message'])

    def test_reset_resize_null_baseline_and_erasure(self):
        a = frame(['ABC', 'XYZ'])
        b = frame(['   ', 'XYZ'], seq=1)
        req = request(b, a, significant=[[0, 0, 0, 2]])
        items = session([req])[0][0]['items']
        self.assertEqual(items[0]['text'], 'current r0 c0-2 blank')
        self.assertEqual(items[1]['text'], 'gone r0 c0-2 baseline «ABC»')
        null = session([request(a, keyframe=True)])[0][0]
        self.assertEqual(len([i for i in null['items'] if i['state'] == 'current']), 2)
        hello = {'type': 'hello', 'protocol': 2, 'slot': 'compose', 'source': 'cells'}
        msgs = [hello, {'type': 'reset', 'reason': 'resize', 't': 2, 'cols': 3, 'rows': 2},
                {'type': 'prime', 'frame': a}, request(a, keyframe=True)]
        output = subprocess.check_output([str(BIN)], input=''.join(json.dumps(m) + '\n' for m in msgs).encode())
        self.assertEqual([json.loads(s)['type'] for s in output.splitlines()], ['ready', 'ok', 'ok', 'composed'])
        malformed = frame(['ABC'])
        malformed['styles'][0] = [[4, 1, 0]]
        self.assertEqual(session([request(malformed, keyframe=True)])[0][0]['type'], 'error')


if __name__ == '__main__':
    unittest.main(verbosity=2)
