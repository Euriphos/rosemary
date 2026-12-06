"""Use the published Chromium source and an independent fresh child per profile."""
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.request

out = Path(sys.argv[1]).resolve()
out.mkdir(parents=True, exist_ok=True)
probe = out / 'probe'
subprocess.run(['xcrun', 'clang', '-arch', 'x86_64', '-Werror', '-Wall', '-Wextra',
                Path(__file__).with_name('probe.c'), '-o', probe],check=True)
base = 'https://raw.githubusercontent.com/chromium/chromium/3a75ada69d1ac06d6903a2c981ab90a8162f1ba0/sandbox/policy/mac/'
def packed(name):
    with urllib.request.urlopen(base+name+'.sb',timeout=15) as page:
        lines=page.read().decode().splitlines()
    return ''.join(line.rstrip()+'\n' for line in lines if line.rstrip() and not line.startswith(';'))
profiles={'open-control':'(version 1)\n(allow default)\n',
          'deny-other':'(version 1)\n(allow default)\n(deny file-read* (literal (param "OTHER_PATH")))\n',
          'allow-directory':'(version 1)\n(deny default (with no-log))\n(allow file-read* (subpath (param "ALLOW_DIR")))\n',
          'gpu':packed('gpu'), 'network':packed('common')+packed('network')}
for role,digest in {'gpu':'ed509f2aa945c3da6644c6dd11a4af500babcb1187085e326af7185295cbd157', 'network':'f85e1c9f34575320075eba21807176744e7515b4acc7b066884e379774dcb946'}.items():
    actual=hashlib.sha256(profiles[role].encode()).hexdigest()
    assert actual==digest, (role,actual)
with tempfile.TemporaryDirectory(prefix='rosemary-seatbelt-observe-') as tmp:
    root=Path(tmp).resolve()
    allowed=root/'allow'
    allowed.mkdir()
    inside=allowed/'input'
    outside=root/'other'
    for path in (inside,outside):path.write_text('fixture\n')
    for name,profile in profiles.items():
        src=out/(name+'.sb')
        src.write_text(profile)
        p=subprocess.run([probe,src,allowed,inside,outside,root/'guest-home'],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=12)
        (out/(name+'.log')).write_bytes(p.stdout)
        (out/(name+'.rc')).write_text(str(p.returncode)+'\n')
        print(name,p.returncode,p.stdout.decode(),flush=True)
shm=out/'native-shm-names'
subprocess.run(['xcrun','clang','-arch','x86_64','-std=c17','-Wall','-Wextra','-Werror',Path(__file__).with_name('native-shm-names.c'),'-o',shm],check=True)
p=subprocess.run([shm],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=12)
(out/'native-shm-names.log').write_bytes(p.stdout)
(out/'native-shm-names.rc').write_text(str(p.returncode)+chr(10))
print(p.stdout.decode(),flush=True)
if p.returncode:sys.exit(1)
resources = out / 'native-resource-decisions'
subprocess.run(['xcrun', 'clang', '-arch', 'x86_64', '-std=c17', '-Wall', '-Wextra', '-Werror',
                '-Wno-deprecated-declarations', Path(__file__).with_name('native-resource-decisions.c'),
                '-o', resources], check=True)
observed = subprocess.run([resources], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=15)
(out / 'native-resource-decisions.log').write_bytes(observed.stdout)
(out / 'native-resource-decisions.rc').write_text(str(observed.returncode) + chr(10))
print(observed.stdout.decode(), flush=True)
if observed.returncode:sys.exit(1)
for role in ('parent', 'helper'):
    name = 'spawn-' + role
    subprocess.run(['xcrun', 'clang', '-arch', 'x86_64', '-O2', '-std=c17', '-Wall', '-Wextra', '-Werror',
                    Path(__file__).with_name(name+'.c'), '-o', out/name], check=True)
with tempfile.TemporaryDirectory(prefix='rosemary-spawn-descriptors-') as tmp:
    files = Path(tmp)
    (files/'named').write_bytes(b'A')
    (files/'other').write_bytes(b'B')
    result = subprocess.run([out/'spawn-parent',out/'spawn-helper',files/'named',files/'other'],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=16)
(out/'native-spawn-inheritance.log').write_bytes(result.stdout)
(out/'native-spawn-inheritance.rc').write_text(str(result.returncode)+chr(10))
print(result.stdout.decode(),flush=True)
if result.returncode:sys.exit(1)
if any(int((out/(name+'.rc')).read_text()) for name in profiles):sys.exit(1)
