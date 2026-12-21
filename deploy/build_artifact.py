"""Build a Linux Actions artifact solely from the public checkout and job outputs."""
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import tarfile
import tempfile

import installer

DEPLOY = Path(__file__).resolve().parent
ARCH = {'amd64': 'x86_64-unknown-linux-musl', 'arm64': 'aarch64-unknown-linux-musl'}


def assemble(stage, binary, web, arch, version, sha):
    if binary.is_symlink() or not binary.is_file() or web.is_symlink():
        raise ValueError('expected a binary and a frontend directory')
    shutil.copyfile(binary, stage / 'simadmin')
    (stage / 'simadmin').chmod(0o755)
    shutil.copytree(web, stage / 'www', symlinks=True)
    for name in ('installer.py', 'install.sh'):
        shutil.copyfile(DEPLOY / name, stage / name)
    (stage / 'install.sh').chmod(0o755)
    (stage / 'system').mkdir()
    unit = stage / 'system' / installer.SERVICE
    shutil.copyfile(DEPLOY / 'system' / installer.SERVICE, unit)
    installer.check_unit(unit)
    (stage / 'devices').mkdir()
    for source in (DEPLOY / 'devices').glob('*/system'):
        shutil.copytree(source, stage / 'devices' / source.parent.name / 'system', symlinks=True)
    files = installer.regular_tree(stage)
    # Legacy OTA readers expect a digest of sorted, newline-delimited web digests.
    web_sums = sorted(installer.digest(f, 'md5') for k, f in files.items() if k.startswith('www/'))
    info = dict(installer_format=1, version=version, commit=sha, arch=ARCH[arch],
                build_time=datetime.now(timezone.utc).isoformat(),
                binary_md5=installer.digest(stage / 'simadmin', 'md5'),
                frontend_md5=hashlib.md5(('\n'.join(web_sums) + '\n').encode()).hexdigest())
    (stage / 'meta.json').write_text(json.dumps(info, indent=2) + '\n', encoding='utf8')
    payload = installer.regular_tree(stage)
    with (stage / 'SHA256SUMS').open('x', encoding='utf8', newline='\n') as manifest:
        for name, file in sorted(payload.items()):
            manifest.write(f'{installer.digest(file)}  {name}\n')
    installer.verify(stage, arch)


def publish(stage, output):
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        archive = Path(tmp) / output.name
        with tarfile.open(archive, 'w:gz', dereference=True) as tar:
            for item in sorted(stage.iterdir()):
                tar.add(item, arcname=item.name)
        # Compare the final stream to the verified inputs, without extracting it.
        expected = {p.relative_to(stage).as_posix(): p for p in stage.rglob('*')}
        with tarfile.open(archive, 'r:gz') as tar:
            for entry in tar:
                path = expected.pop(entry.name, None)
                if path is None or entry.mode != path.stat().st_mode & 0o7777:
                    raise ValueError('unexpected archive member or mode')
                if path.is_dir() and entry.isdir():
                    continue
                if not entry.isfile() or not path.is_file() or entry.size != path.stat().st_size:
                    raise ValueError('archive layout mismatch')
                with tar.extractfile(entry) as stream:
                    if hashlib.file_digest(stream, 'sha256').hexdigest() != installer.digest(path):
                        raise ValueError('archive content mismatch')
        if expected:
            raise ValueError('archive incomplete')
        checksum = installer.digest(archive)
        archive.replace(output)
        output.with_name(output.name + '.sha256').write_text(f'{checksum}  {output.name}\n', encoding='ascii')


if __name__ == '__main__':
    root = DEPLOY.parent
    arch = os.environ['ARCH']
    if ARCH[arch] != os.environ['TARGET']:
        raise ValueError('architecture and target disagree')
    binary = root / 'backend/target' / ARCH[arch] / 'release/simadmin'
    with tempfile.TemporaryDirectory() as work:
        assemble(Path(work), binary, root / 'frontend/dist', arch, os.environ['VERSION'], os.environ['GITHUB_SHA'])
        publish(Path(work), root / 'release' / f'simadmin-linux-{arch}.tar.gz')
