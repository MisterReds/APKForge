Source and license information for embedded APKForge terminal.

Termux repository: https://github.com/termux/termux-app
terminal-emulator and terminal-view Java sources copied from upstream master
commit 8629e632fcb95da272221be327db653fb24befe9.
Native arm64 libtermux.so extracted from official Termux v0.118.3 GitHub release APK.
Corresponding JNI source in native/termux.c from tag v0.118.3 commit
5b657c6adf4304e5198951ce815fe0205dcac29c.

Licensing: Termux repository GPLv3-only with exceptions documented in LICENSE.md,
including Apache-2.0-origin components from Android Terminal Emulator.
Upstream TerminalView and emulator Java classes redistributed with attribution;
GPL-3.0 text included in GPL-3.0.txt.

No official Termux bootstrap, bash, apt, pkg or compiler packages ship in APKForge v0.6.
Those binaries need a custom app prefix and cannot run under an arbitrary package.
