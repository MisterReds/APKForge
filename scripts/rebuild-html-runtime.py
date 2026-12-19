"""Refresh only the external HTML-app template. Requires JDK 17 and Android build-tools."""
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / 'legacy/template'
DEST = ROOT / 'native/crates/apkforge-android/assets/html-runtime.apk'


def main():
    android = Path(os.environ['ANDROID_JAR']).resolve()
    tools = Path(os.environ['ANDROID_BUILD_TOOLS']).resolve()
    javac = [os.environ.get('JAVAC', 'javac')]
    if os.environ.get('JAVA_HOME'):
        javac.append('-J-Djava.home=' + os.environ['JAVA_HOME'])
    with TemporaryDirectory() as work:
        tmp = Path(work)
        subprocess.run([*javac, '--release', '8', '-classpath', android, '-d', tmp,
                        SRC / 'src/org/apkforge/webapp/WebActivity.java'], check=True)
        # The anonymous WebViewClient is in WebActivity$1.class. Passing only
        # WebActivity.class produces a valid APK that crashes on first launch.
        classes = sorted(tmp.rglob('*.class'))
        subprocess.run(['java', '-cp', tools / 'lib/d8.jar', 'com.android.tools.r8.D8',
                        '--min-api', '26', '--lib', android, '--output', tmp, *classes], check=True)
        dex = tmp / 'classes.dex'
        dump = subprocess.check_output([tools / 'dexdump', dex], text=True)
        for path in classes:
            name = path.relative_to(tmp).with_suffix('').as_posix()
            if not any('Class descriptor' in line and f"'L{name};'" in line
                       for line in dump.splitlines()):
                raise RuntimeError(f'Missing class definition: {name}')
        out = tmp / 'runtime.apk'
        subprocess.run([tools / 'aapt2', 'link', '--manifest', SRC / 'AndroidManifest.xml',
                        '-I', android, '-o', out], check=True)
        with ZipFile(out, 'a') as archive:
            for name, source in [('classes.dex', dex), ('assets/index.html', SRC / 'assets/index.html')]:
                archive.writestr(ZipInfo(name), source.read_bytes(), compress_type=ZIP_DEFLATED)
        DEST.write_bytes(out.read_bytes())
        print(f'{DEST}: {len(classes)} classes, {DEST.stat().st_size} bytes')


if __name__ == '__main__':
    main()
