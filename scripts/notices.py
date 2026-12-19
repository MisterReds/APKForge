"""Assemble a copy of dependency attributions from the locked Android dependency graph."""
import json
from pathlib import Path
import subprocess
from zipfile import ZipFile, ZIP_DEFLATED

repo = Path(__file__).resolve().parents[1]
meta = json.loads(subprocess.check_output([
    'cargo','metadata','--format-version','1','--locked',
    '--filter-platform','aarch64-linux-android',
    '--features','apkforge-android/native-html-build,apkforge-android/qwen-agent',
], cwd=repo/'native'))
version = next(p['version'] for p in meta['packages'] if p['name']=='apkforge-android')
out = repo/'dist'/f'APKForge-{version}-notices.zip'
out.parent.mkdir(exist_ok=True)
with ZipFile(out,'w',compression=ZIP_DEFLATED,strict_timestamps=False) as z:
    rows = ['APKForge Preview '+version+' · Android ARM64', 'Cargo dependencies, including build tools', '']
    for p in meta['packages']:
        if not p['source']:
            continue
        crate = p['name']+'-'+p['version']
        rows.append(f"{crate}  {p['license'] or p['license_file']}  https://crates.io/crates/{p['name']}/{p['version']}")
        source = Path(p['manifest_path']).parent
        for f in source.rglob('*'):
            if not f.is_file() or f.is_symlink():
                continue
            if f.name.lower().startswith(('copying','license','licence','copyright','notice','unlicense')) or (p['name']=='epaint_default_fonts' and f.suffix=='.txt'):
                if f.stat().st_size < 256*1024 and b'\0' not in f.read_bytes():
                    z.write(f, str(Path('crates')/crate/f.relative_to(source)))
    z.writestr('DEPENDENCIES.txt','\n'.join(rows)+'\n')
    z.write(repo/'native/crates/apkforge-android/runtime-libs/proot-LICENSE.txt','PRoot/LICENSE.txt')
print(out.name)
