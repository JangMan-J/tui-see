#!/usr/bin/env python3
"""Protocol spy separator / independent effective-style exact detector."""
import json
import sys

previous = None
slot = None

def grid(frame):
    result = []
    for row, cells in enumerate(frame['cells']):
        styles = [None] * frame['cols']
        for start, length, index in frame['styles'][row]:
            for col in range(start, start + length):
                styles[col] = frame['style_table'][index]
        result.append([(ch, styles[col]) for col, ch in enumerate(cells)])
    return result

for line in sys.stdin:
    msg = json.loads(line)
    ty = msg['type']
    if ty == 'hello':
        slot = msg['slot']
        out = {'type': 'ready'}
    elif ty == 'reset':
        previous = None
        out = {'type': 'ok'}
    elif ty == 'prime':
        if slot == 'detect':
            previous = grid(msg['frame'])
        out = {'type': 'ok'}
    elif ty == 'detect':
        frame = msg['frame']
        current = grid(frame)
        changes = []
        for r, row in enumerate(current):
            for c, now in enumerate(row):
                before = previous[r][c]
                if now != before:
                    kind = ('both' if now[0] != before[0] and now[1] != before[1]
                            else 'glyph' if now[0] != before[0] else 'style')
                    changes.append({'rect': [r, c, r, c], 'kind': kind, 'mag': None})
        previous = current
        out = {'type': 'changes', 'seq': frame['seq'], 'changes': changes}
    elif ty == 'separate':
        out = {'type': 'separated', 'seq': msg['frame']['seq'],
               'significant': [ch['rect'] for ch in msg['changes']],
               'suppressed': [], 'animations': [], 'observed_changes': msg['changes']}
    else:
        out = {'type': 'error', 'message': 'unexpected request: ' + ty}
    print(json.dumps(out, separators=(',', ':')), flush=True)
