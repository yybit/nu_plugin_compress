[![crates.io](https://img.shields.io/crates/v/nu_plugin_compress.svg)](https://crates.io/crates/nu_plugin_compress)
[![docs.rs](https://docs.rs/nu_plugin_compress/badge.svg)](https://docs.rs/nu_plugin_compress)

## nu_plugin_compress
A nushell plugin for compression and decompression, supporting zstd, gzip, bzip2, and xz, and for tar and zip archives.
## Status

Supported compression formats include:

|Type|Compress Command|Decompress Command|
|--|--|--|
|gzip|to gz|from gz|
|zstd|to zst|from zst|
|xz|to xz|from xz|
|bzip2|to bz2|from bz2|

Supported archive formats are tar and zip. An archive is handled as an **archive table**:
one row per entry, with the columns name, type, size, modified, mode, target (for
symlinks) and data. These commands convert to and from it:

```
folder on disk ──archive open──────────▶ archive table ──archive save──▶ folder on disk
archive bytes  ──from archive/zip/tar──▶ archive table ──to zip/tar────▶ archive bytes
```

|Command|Input|Output|
|--|--|--|
|archive open|files and directories on disk|archive table|
|archive save|archive table or archive bytes|files and directories on disk|
|from archive|zip or tar bytes, format detected|archive table|
|from tar, from zip|archive bytes of that format|archive table|
|to tar, to zip|archive table|archive bytes|

Only `archive open` and `archive save` touch the disk. `from archive` and `archive save`
recognize zip and tar from the data, including tar compressed with gzip, zstd, xz or
bzip2, so they work whether or not `open` or `http get` already converted the input.
`save x.zip` runs `to zip` for you.

### Installation
```shell
cargo install nu_plugin_compress
plugin add ~/.cargo/bin/nu_plugin_compress
plugin use compress
```

### Usage
```shell
# compress and save
"hello" | to gz | save hello.gz
# compress with level 7, Default level is 3
"hello" | to xz -l 7
# decompress and print
open hello.gz | decode
# archive and compress
tar cvf - hello.txt | to gz | save hello.tar.gz
# decompress and unarchive
open hello.tar.gz | tar xvf -
# zip a directory; save picks `to zip` from the extension
archive open src | save src.zip
# compressed tar of the current directory's contents, leaving some out
archive open . | where name !~ '^target' | to tar | to zst | save project.tar.zst
# unzip into the current directory, recreating src/
open src.zip | archive save .
# extract a compressed tar elsewhere
open project.tar.zst | archive save out
# download and extract any supported archive
http get https://example.com/release.zip | archive save out
# list an archive without the contents
http get --raw https://example.com/release.tar.gz | from archive --list
open project.tar.zst | from tar --list
# read one entry
open src.zip | where name == src/main.rs | get 0.data | decode
# create an archive from data in memory
[{name: notes/a.txt, data: "hello"}, {name: run.sh, data: "echo hi", mode: "rwxr-xr-x"}] | to tar
```

`archive open src` stores entries as `src`, `src/...`; `archive open .` stores the
directory's contents without a prefix. Symlinks inside a directory stay symlinks. Other
special files, such as FIFOs and devices, become `other` rows without contents.

`to tar` and `to zip` read nothing from disk: a file row needs its data, a symlink or
hardlink row its target. Stored names use `/` separators; absolute names and names
containing `..` are rejected. Zip has no hardlinks, so `to zip` rejects them. Modes are
reported as the nine `rwx` bits, so setuid, setgid and sticky bits are lost on a round
trip.

Archives are handled in memory: `archive open` reads every file before producing rows,
`to tar` and `to zip` build the whole archive before writing it, and `from zip` reads the
whole archive first. Peak memory is about the size of the input files plus the archive.

`from tar` and `from zip` report names as stored, which can be absolute or contain `..`.
`archive save` rejects those, along with symlinks that lead outside the destination, and
won't overwrite existing files without `--force`. It always takes a destination; use `.`
for the current directory. Pass `--list` to `from archive`, `from tar` or `from zip` to
leave out the data column.

### Example
```shell
> open hello.gz
Length: unknown (stream) | printable whitespace ascii_other non_ascii
00000000:   68 65 6c 6c  6f                                      hello
```