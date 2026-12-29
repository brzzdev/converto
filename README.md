# converto

converto makes a folder of photos and videos take up less space. It converts each file to a newer format that needs fewer bytes for much the same picture, and keeps the new file only if it's enough smaller.

It runs in the terminal, on macOS and Linux. You give it a folder or a single file:

```sh
converto ~/Pictures/Holiday
```

It says what it found, asks a few questions, and then starts. To see what it would do first, without changing anything, add `--dry-run`.

Below, an **original** is your file as it was, and a **result** is the new file made from it.

## What happens to your files

**Most conversions lose a little detail.** The JPEG XL, WebP, H.265, and AV1 settings aim for high quality, but the results aren't exact copies, and you may see a difference in some files. How much space you save depends on your files, and some won't shrink at all. Try converto on a copy of a few files first, and look closely at the results.

Only one choice keeps every pixel of your photos: lossless JPEG XL. Videos always lose a little detail.

### What converto promises

- **Nothing is overwritten.** If another file already has the name a result would get, converto uses a different name or leaves the original alone.
- **Your original stays where it is until its result has passed every check.** For example, the result has to open in full, be the right size, and, for a video, have the same length and the same sound and subtitle tracks.
- **If there's any doubt, the original is left alone.** The summary at the end says why, and the other files carry on.
- **Stopping early is safe.** You can press Ctrl+C at any time, and converto tidies up after itself. If it crashes, run it on the same folder again. It starts by finishing or undoing whatever was cut short.

A result keeps its original's modification date, permissions, and extended attributes, which include Finder tags and comments on a Mac. On a Mac it keeps the creation date too. Details inside the file, such as when and where a photo was taken, are kept as well, apart from [the ones listed below](#what-can-be-lost).

### What happens to the originals

converto asks what to do with them. You can also choose with `--originals`.

| Choice | What happens | When space is freed |
| --- | --- | --- |
| `trash` | Each original moves to the Trash, and its result takes its place | Only once you empty the Trash |
| `keep` | Originals stay where they are. Results go in a new folder beside yours, such as `Holiday (converted)`, or beside a single file as `clip (converted).mp4` | Only once you delete the originals yourself |
| `delete` | Each original is deleted for good, and its result takes its place | Straight away |

- **`delete` can't be undone.** If a result turns out to have lost something you wanted, the original is gone. converto offers it only on disks that have no Trash, such as some USB sticks and network drives. It never deletes originals on a disk that has a Trash.
- **Read the summary before you empty the Trash.** In rare cases, a file fails after its original has moved there, so the Trash may hold the only copy. The summary says so if that happens.

### What can be lost

**Damage can go unnoticed.** converto leaves a photo or video alone if it's cut short, or if the tools that read it report an error. Some damaged photos and videos still open without an error, though, and converto can't tell. The result then has the same damage. If you keep the original, or it's still in the Trash, you've lost nothing. If it was deleted, its exact contents are gone, and so is any chance of repairing them.

**Some details inside files can be dropped, and converto doesn't tell you:**

- **Captions stored as IPTC**, an older way of adding a caption to a JPEG, when the JPEG becomes a WebP or an ordinary JPEG XL. Many apps store the same caption in a newer way too, and that copy is kept.
- **Comments and text notes** inside PNGs and GIFs, and inside JPEGs that become a WebP or an ordinary JPEG XL.
- **Content credentials**, which record how a photo or video was made or edited. Only a JPEG that becomes a lossless JPEG XL is sure to keep them.
- **Unusual private data** that some apps and cameras add to videos.
- **A camera's own private data** when a MOV becomes an MKV. The date, the place, and the make and model of the camera are kept.
- **A few rarely used HDR details** in videos, such as how bright the room should be.
- **The names of sound and subtitle tracks** in MP4 and MOV files, if you have `ffmpeg` 7.1. Newer versions keep them.

Some videos also hold a hidden track of data, such as a phone's motion readings. That's dropped too, and the summary says how many videos lost one.

**Names change.** `beach.jpg` becomes `beach.jxl`, for example. Anything that refers to the original by its name, such as a video project, a link, or a `beach.jpg.xmp` file from a photo editor, isn't updated and may stop finding it.

### What converto never touches

- **Libraries that belong to an app:** Photos, iMovie, Final Cut, Lightroom, Logic, and similar. Your Photos library is safe even if it's inside the folder you choose.
- **Live Photos.** A Live Photo is a photo and a short `.MOV` video with the same name, and both are left alone. converto can't recognise one if the two files have different names, are in different folders, or have a video that isn't a `.MOV`.
- **Folders from discs and camcorders**, such as `VIDEO_TS`, `BDMV`, and `AVCHD`.
- **Apps, and your home `Library` folder** on a Mac. Folders from iCloud Drive, Dropbox, and similar are fine to choose.
- **Hidden files and folders**, unless you choose one yourself.
- **Links**, and files that have more than one name on the disk (hard links).
- **Other disks** that show up inside the folder you choose.
- **Git repositories** inside the folder you choose.
- **Raw photos, TIFF, BMP, and AVIF.**

### What converto skips

converto leaves a file alone if converting it would lose something that matters. The summary counts these files and gives the reason. The most common are:

- **Photos that hold more than one picture**, such as brightness data for HDR screens or depth data from portrait mode. Many photos from recent phones do.
- **Motion photos**, which are photos with a short video hidden inside, as some Android phones save.
- **HDR photos, and some with unusual colours**, if you chose WebP, which can't store them.
- **Animated pictures**, except GIFs, which become animated WebPs.
- **Photos that are already WebP or JPEG XL** and have already lost detail that way.
- **Videos with interlaced, transparent, or 3D pictures**, HDR10+, or some kinds of Dolby Vision. Ordinary HDR, and the Dolby Vision that iPhones record, are kept.

A result also has to be enough smaller to be worth it. It must take up at most 90% of the original's size, or at most half if the original is already in an efficient format: H.265, AV1, VP9, or HEIC. Otherwise the original stays, and the summary lists it by name.

## Installing

> [!NOTE]
> converto hasn't been released yet, so for now you can only [build it from source](#build-from-source). It also hasn't been tried on many real photos and videos from phones and cameras.

You need a Mac with Apple silicon (M1 or later) and macOS 15 or later, or a Linux computer with an arm64 or x86-64 processor. Intel Macs aren't supported.

### Homebrew

This is the easiest way, on both macOS and Linux. If you don't have Homebrew, [install it first](https://brew.sh). Then open a terminal and run:

```sh
brew install brzzdev/tap/converto
```

This also installs [the tools converto needs](#the-tools-converto-needs), so there's nothing else to do.

### Download

First install [the tools converto needs](#the-tools-converto-needs). Then run the commands for your system. They ask for your password, because they put converto where every user can run it.

On a Mac:

```sh
cd /tmp
curl -fLO https://github.com/brzzdev/converto/releases/latest/download/converto-aarch64-apple-darwin.tar.gz
tar -xzf converto-aarch64-apple-darwin.tar.gz
cd converto-aarch64-apple-darwin
sudo mkdir -p /usr/local/bin
sudo install converto /usr/local/bin/
```

On Linux:

```sh
cd /tmp
curl -fLO "https://github.com/brzzdev/converto/releases/latest/download/converto-$(uname -m)-unknown-linux-musl.tar.gz"
tar -xzf "converto-$(uname -m)-unknown-linux-musl.tar.gz"
cd "converto-$(uname -m)-unknown-linux-musl"
sudo install converto /usr/local/bin/
```

To check that it worked, run `converto --version`.

### Build from source

First install [the tools converto needs](#the-tools-converto-needs), [Rust](https://rustup.rs), and a C compiler. On a Mac, `xcode-select --install` installs the compiler. On Linux, it's usually the `gcc` package. Then run:

```sh
git clone https://github.com/brzzdev/converto.git
cd converto
cargo install --locked --path .
```

### The tools converto needs

converto doesn't convert files itself. It runs other programs that do, and Homebrew installs them for you if you use the command above. Otherwise, install them with the command for your system:

| System | Command |
| --- | --- |
| Any, with Homebrew | `brew install ffmpeg jpeg-xl libheif webp` |
| Debian 13, Ubuntu 26.04, or later | `sudo apt install ffmpeg libjxl-tools webp libheif-examples libheif-plugin-libde265` |
| Fedora 44 or later, with [RPM Fusion](https://rpmfusion.org/Configuration) turned on | `sudo dnf install --allowerasing ffmpeg libjxl-utils libwebp-tools libheif-tools libheif-freeworld` |
| Arch | `sudo pacman -S ffmpeg libjxl libwebp-utils libheif` |

On Fedora, `--allowerasing` lets the full `ffmpeg` take the place of the limited one that Fedora comes with.

The tools in Debian 12 and Ubuntu 24.04 are too old. Use Homebrew there.

On any other system, install these versions or later:

| Tool | Oldest version | Needed for |
| --- | --- | --- |
| `ffmpeg` and `ffprobe` | 7.1, with `libx265` for H.265 and `libsvtav1` for AV1 | Videos, and checking for Live Photos |
| `cjxl` and `djxl` | 0.11 | JPEG XL |
| `cwebp`, `dwebp`, `gif2webp`, and `webpmux` | 1.5 | WebP, and animated GIFs |
| `heif-dec` | 1.21, with support for reading HEIC | HEIC photos |

If a tool is missing or too old, converto says which one before it changes anything.

### Tab completion

With tab completion, you can press Tab to fill in converto's options. Homebrew installs it, but your shell may need [one more step](https://docs.brew.sh/Shell-Completion) to use it.

Otherwise, copy the file for your shell. Run these commands in the folder you unpacked or cloned:

- **zsh**, which Macs use:

  ```sh
  sudo mkdir -p /usr/local/share/zsh/site-functions
  sudo cp completions/_converto /usr/local/share/zsh/site-functions/
  ```

  If Tab still doesn't fill anything in after you open a new terminal, add the line `autoload -U compinit && compinit` to the file `.zshrc` in your home folder.

- **bash**, which most Linux systems use. It needs the `bash-completion` package:

  ```sh
  mkdir -p ~/.local/share/bash-completion/completions
  cp completions/converto.bash ~/.local/share/bash-completion/completions/converto
  ```

- **fish**:

  ```sh
  mkdir -p ~/.config/fish/completions
  cp completions/converto.fish ~/.config/fish/completions/
  ```

### Where it's been tested

Every change is tested on these systems:

- macOS 15, 26, and 27 on Apple silicon, with the tools from Homebrew
- Debian 13 on x86-64, with its own packages
- Ubuntu 26.04 on arm64, with its own packages

Any other Linux system on arm64 or x86-64 should work if its tools are new enough, but hasn't been tested. That includes the Fedora and Arch commands above.

## Using converto

Type `converto` and a space, drag a folder from your file manager into the terminal, and press Enter. converto includes the folders inside it, and asks only the questions that matter for your files. The first answer to each is a good one if you aren't sure.

After the questions, it prints your choices as a single command, so that you can run it again without being asked.

### Options

| Option | Choices |
| --- | --- |
| `--only` | `images` or `videos`. Leave it out for both |
| `--cloud` | `leave` files that are only in the cloud, or `download` them, which leaves them on your Mac afterwards. Mac only |
| `--images` | `jxl`, `webp`, or `jxl-lossless`. See [Formats](#formats) |
| `--videos` | `h265` or `av1`. See [Formats](#formats) |
| `--originals` | `trash`, `keep`, or `delete`. See [What happens to the originals](#what-happens-to-the-originals) |
| `--mode` | `fast` or `gentle`. See [Fast and gentle](#fast-and-gentle) |
| `--no-subfolders` | Leaves out the folders inside the one you chose |
| `--dry-run` | Lists what would happen to each file, and changes nothing |

For example, this shrinks only the photos, and keeps the originals:

```sh
converto ~/Pictures/Holiday --only images --images webp --originals keep --mode gentle
```

In a script, where nobody can answer questions, give `--images`, `--videos`, `--originals`, and `--mode`. With `--only`, leave out the format for the other kind. If some files are only in the cloud, `--cloud` is needed too.

### Formats

| Photos | |
| --- | --- |
| `jxl` | JPEG XL. Opens in Apple's own apps and most new browsers, but not in many other apps yet |
| `webp` | WebP. Opens almost everywhere |
| `jxl-lossless` | JPEG XL that keeps every pixel exactly. The results are larger |

| Videos | |
| --- | --- |
| `h265` | H.265, also called HEVC. Plays on almost any recent device |
| `av1` | AV1. Much faster to convert and about the same size, but needs a newer device to play well |

converto reads these files:

- **Photos:** JPEG, PNG, GIF, WebP, HEIC, and JPEG XL. Animated GIFs become animated WebPs, whichever format you choose.
- **Videos:** MP4, MOV, MKV, WebM, AVI, WMV, FLV, 3GP, and MPEG. A video becomes an MP4 if that can hold all its sound and subtitle tracks, which are copied unchanged. Otherwise it becomes an MKV, which QuickTime can't open. An MKV stays an MKV.

### Fast and gentle

Converting videos can take hours. `fast` finishes soonest, but may slow down other heavy work. `gentle` lets other programs go first, and takes about three to four times as long. The results are the same.

On Linux, `gentle` doesn't help other people who are logged in separately, such as someone using the desktop while you run converto over SSH.

### Stopping and running again

- **Ctrl+C** stops converto. **Ctrl+Z** pauses it, and typing `fg` carries on.
- **A Mac stays awake while converto runs**, unless you close the lid. Linux may go to sleep if it's set to.
- **Run the same command again to do the rest.** If you kept the originals, the ones already converted are passed over. If you didn't, converto sees each result as a file like any other. It passes over most converted photos, but tries videos again, and converts one a second time only if that halves its size.
- **converto doesn't remember which files didn't shrink enough**, so it tries those again too.
- **If you kept the originals and want another format**, delete the `(converted)` folder first.
- **converto leaves some space free on your disk.** If a file might not fit, it's skipped and listed.

### Exit codes

These are for scripts. A program gives one of these numbers when it ends.

| Code | Meaning |
| --- | --- |
| 0 | It finished, and no file failed |
| 1 | Something needs fixing first, such as a missing tool or a folder that can't be written to |
| 2 | The command needs changing, and nothing was converted |
| 3 | It finished, but some files failed |
| 130, 129, or 143 | It was stopped by Ctrl+C, a closed terminal, or a request to quit |

## Licence

[AGPL-3.0-or-later](LICENSE)
