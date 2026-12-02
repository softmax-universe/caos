#!/usr/bin/env python3
"""Local ABI smoke tests. CAS commands alone are mocked, not a stack suite.
Run with Go >=1.25 on PATH: python3 tests/lint/local-tool-result-abi.py.
All CAS paths are rewritten in temporary source copies, never on the host.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
TOOLS = ['github', 'caos-session', 'caos-session-list', 'read-trace', 'caos-test-result', 'ci-status', 'create-squashed-stack', 'import-source', 'move-sed', 'publish-source', 'stack-merge-to-master', 'stack-publish', 'stack-sync']
with tempfile.TemporaryDirectory(prefix='tool-result-abi-') as tmp:
    tmp = Path(tmp)
    cas = tmp / 'cas'
    (cas / 'args').mkdir(parents=True)
    bin_dir = tmp / 'bin'
    bin_dir.mkdir()
    fake = bin_dir / 'caos'
    fake.write_text('''#!/usr/bin/env python3
import pathlib, shutil, sys
if sys.argv[1] == 'get': pass
elif sys.argv[1] == 'put': shutil.copytree(sys.argv[2], sys.argv[3])
elif sys.argv[1] == 'get-hash':
    shutil.copytree(pathlib.Path(sys.argv[3]).parent / 'fixture', sys.argv[3])
else: raise SystemExit('unexpected mock operation: ' + str(sys.argv))
''')
    fake.chmod(0o755)
    env = dict(os.environ, PATH=str(bin_dir)+os.pathsep+os.environ['PATH'])
    env.pop('CAOS_SERVER_URL', None)
    binaries = {}
    for tool in TOOLS:
        proj = tmp / tool
        shutil.copytree(ROOT / 'std/go/prelude', proj)
        for p in (proj/'w').glob('*.go'):
            p.write_text(p.read_text().replace('/cas/', str(cas)+'/'))
        source = (ROOT / 'std' / tool / 'worker.go').read_text()
        (proj/'worker.go').write_text(source.replace('/cas/', str(cas)+'/').replace('/secret/', str(tmp/'secret')+'/'))
        subprocess.run(['go', 'vet', '.'], cwd=proj, env=env, check=True)
        binary = proj / 'worker'
        subprocess.run(['go', 'build', '-o', str(binary), '.'], cwd=proj, env=env, check=True)
        binaries[tool] = binary

    def run(tool, args, failed, contains):
        shutil.rmtree(cas/'args')
        (cas/'args').mkdir()
        for name, text in args.items(): (cas/'args'/name).write_text(text)
        for name in ['out', 'rec']:
            if (cas/name).exists(): shutil.rmtree(cas/name)
        subprocess.run([str(binaries[tool])], env=env, check=True)
        out = cas/'out'
        assert out.is_dir() and (out/'stdout').is_file(), tool
        assert (out/'failed').exists() == failed, tool
        assert contains in (out/'stdout').read_text(), tool
        print('PASS', tool, sorted(args), 'failed='+str(failed))

    # Unknown batch operations and skipped writes are structured failed results.
    run('github', {'batch': json.dumps([{'op':'invalid'}, {'op':'invalid'}])}, True, 'skipped')
    run('caos-session', {'hash':'bad'}, False, 'not a hash')
    run('caos-session-list', {}, False, 'CAOS_SERVER_URL')
    run('read-trace', {'hash':'bad'}, False, 'not a hash')
    run('caos-test-result', {'hash':'bad'}, True, 'not a hash')
    run('caos-test-result', {'hash':'a'*40, 'log':'../outside'}, True, 'log must be')
    fixture = cas/'fixture'
    fixture.mkdir()
    (fixture/'verdict').write_text('FAIL')
    (fixture/'seconds').write_text('2')
    (fixture/'output').write_text('FAILED test diagnostic, not a failed reader')
    run('caos-test-result', {'hash':'a'*40}, False, 'FAILED test diagnostic')
    run('caos-test-result', {'hash':'a'*40, 'log':'server'}, True, 'has no server.log')
    print('All 8 local worker ABI cases passed (CAS mocked).')
