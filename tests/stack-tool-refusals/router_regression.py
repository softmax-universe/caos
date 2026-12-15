#!/usr/bin/env python3
"""Host regression for the real bash routers; only the CAS CLI is mocked.

Run with python3 tests/stack-tool-refusals/router_regression.py. This does not
replace the staged in-stack worker test. Paths are relocated into a temporary
directory so no host /cas or /tmp worker state is touched.
"""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]
MOCK = '''#!/usr/bin/env python3
import os
from pathlib import Path
import shutil
import sys
args = sys.argv[1:]
with open(os.environ['CALL_LOG'], 'a') as log:
    log.write(' '.join(args) + '\\n')
if args[0] == 'get':
    pass
elif args[0] == 'hash':
    if not Path(args[1]).exists():
        sys.exit('missing root')
    print('fake-tree')
elif args[0] == 'resolve':
    Path(args[-1]).mkdir(parents=True)
elif args[0] == 'put':
    shutil.copytree(args[1], args[2])
else:
    sys.exit('unexpected downstream call: ' + ' '.join(args))
'''


class RouterRegression(unittest.TestCase):
    def test_terminal_answers(self):
        for tool in ('caos-build', 'caos-test'):
            for has_root in (False, True):
                with self.subTest(tool=tool, has_root=has_root):
                    with tempfile.TemporaryDirectory() as directory:
                        tmp = Path(directory)
                        cas = tmp / 'cas'
                        (cas / 'args').mkdir(parents=True)
                        if has_root:
                            (cas / 'args/root').mkdir()
                            (cas / 'args/root/README').write_text('not caos\n')
                        binary = tmp / 'bin'
                        binary.mkdir()
                        mock = binary / 'caos'
                        mock.write_text(MOCK)
                        mock.chmod(0o755)
                        source = (REPO / 'std' / tool / 'worker.sh').read_text()
                        source = source.replace('/cas/', str(cas) + '/')
                        source = source.replace('/tmp/' + tool + '-answer', str(tmp / 'answer'))
                        script = tmp / 'worker.sh'
                        script.write_text(source)
                        log = tmp / 'calls'
                        env = dict(os.environ, PATH=str(binary) + os.pathsep + os.environ['PATH'], CALL_LOG=str(log))
                        result = subprocess.run(['bash', str(script)], env=env, capture_output=True, text=True)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        answer = cas / 'out'
                        self.assertEqual((answer / 'failed').exists(), not has_root)
                        expected = 'specific to the caos codebase' if has_root else 'nothing is at the root path'
                        self.assertIn(expected, (answer / 'stdout').read_text())
                        calls = log.read_text().splitlines()
                        self.assertTrue(calls[-1].startswith('put '), calls)
                        if not has_root:
                            self.assertEqual(len(calls), 1, calls)


if __name__ == '__main__':
    unittest.main()
