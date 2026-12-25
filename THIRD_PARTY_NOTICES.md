# Third-party notices

This program uses **LAME**, covered by the LGPL.

- **LAME 4.0** (MP3 encoder, <https://lame.sourceforge.io>): GNU Library General Public License 2 or later, text in
  `licenses/LAME-COPYING.txt`. Linked statically and unmodified. Its source is in the crate
  [mp3lame-sys 0.2.0](https://crates.io/crates/mp3lame-sys/0.2.0).
- [mp3lame-encoder 0.3.0](https://crates.io/crates/mp3lame-encoder/0.3.0) and **mp3lame-sys** (Rust wrapper of LAME): GNU Lesser
  General Public License 3, texts in `licenses/LGPL-3.0.txt` and `licenses/GPL-3.0.txt`.

The full source of this program with its `Cargo.lock` and its build workflow is at
<https://github.com/ntjapps/ntj-tf5-multicoder>. Version X.Y.Z is the tag `vX.Y.Z`; the program shows its version and commit under
**About**. So anyone can build the program again with a changed LAME.

The other Rust libraries are under permissive licences (MIT, Apache-2.0, BSD, Zlib, ISC, CDLA-Permissive-2.0 and similar). The fonts in the window are
Ubuntu Light (Ubuntu Font Licence 1.0), Noto Emoji (SIL Open Font License 1.1), Hack (MIT and Bitstream Vera) and the emoji icon
font (MIT). The names, versions and licence texts of all of them are in `licenses/THIRD-PARTY.txt` in the download.
