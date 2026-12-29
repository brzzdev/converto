# converto

converto makes a folder of photos and videos take up less space. It converts each file to a newer format that needs fewer bytes for much the same picture, and keeps the new file only if it saves enough space.

It runs in the terminal, on macOS and Linux. You give it a folder or a single file, and it asks a few questions before it starts:

```sh
converto ~/Pictures/Holiday
```

How much you save depends on your files. converto leaves many alone, including your Photos library, and many photos that come straight from a recent phone.

Below, an **original** is your file as it was, and a **result** is the new file made from it.

## What happens to your files

In short:

- **Most conversions lose a little detail**, and some details inside files are dropped. Both are explained below.
- **Your originals go to the Trash** unless you choose otherwise. Don't store them there: some computers empty the Trash by themselves, often after 30 days.
- **If a result fails any check, its original is left alone.**
- **Back up anything you couldn't bear to lose** before you start.

### Try it safely first

See what converto would try with each file, without changing anything:

```sh
converto ~/Pictures/Holiday --dry-run
```

It can't know in advance which results will save enough space, or everything that would make it skip a file. It may ask questions, but your answers change nothing. If it then prints a command, that's for a real run, which does convert your files.

Next, convert the folder but keep the originals. The results go in a folder beside it, `Holiday (converted)`, so you can compare them:

```sh
converto ~/Pictures/Holiday --originals keep
```

**Don't then delete the whole `Holiday` folder.** The new folder holds only converted files. Everything that converto left alone, and any file that isn't a photo or video, is still only in `Holiday`. Delete only the originals whose results you've checked.

### How the results look

The usual settings aim for high quality, but you may see a difference in some files, so look closely at a few before you get rid of any originals. Only JPEG XL lossless keeps every pixel of your photos. Videos always lose a little detail.

### What converto promises

- **Nothing is overwritten.** If another file already has a result's name, converto uses a different name or leaves the original alone. Don't let other programs change files in the folder while converto is working on it.
- **An original isn't moved or deleted until its result has passed every check.** A photo's result has to open in full, at the same size and the same way up. A video's has to have the same size and length, and all the sound and subtitles. When a JPEG, PNG, or WebP becomes a JPEG XL lossless, converto also checks that nothing in the picture has changed.
- **If there's any doubt, the original is left alone.** The summary at the end says why, and the other files carry on.
- **Stopping early is safe.** Press Ctrl+C at any time, and converto tidies up after itself.
- **After a crash, run converto on the same folder again before you empty the Trash.** Until then, the only copy of a file may be in the Trash, or in a hidden folder called `.converto`. converto finishes or undoes whatever was cut short, which can include deleting an original that the earlier run was told to delete. If it says that something couldn't be repaired, do what it says before you empty the Trash or delete that folder.

A result keeps its original's modification date and permissions, and on a Mac its creation date, Finder tags, and comments. When and where a photo was taken, and most other details inside it, are kept too, apart from [the ones listed below](#what-can-be-lost).

### What happens to the originals

converto asks what to do with them. You can also choose with `--originals`.

| Choice | What happens | When space is freed |
| --- | --- | --- |
| `trash` | Each original moves to the Trash, and its result takes its place | Only once the Trash is emptied |
| `keep` | Originals stay where they are. Results go in a folder beside yours, such as `Holiday (converted)`, or beside a single file as `clip (converted).mp4`. For a whole disk, the folder goes inside it | Only once you delete the originals yourself |
| `delete` | Each original is deleted for good, and its result takes its place | Straight away |

- **To get an original back**, move it out of the Trash into a different folder, because its result may have the same name. A Mac deletes files from iCloud Drive after 30 days in the Trash, and can be set to do the same with every file.
- **`delete` can't be undone.** converto offers it only where it can't use a Trash, as on some USB sticks and network drives.
- **Read the summary before you empty the Trash.** It usually says "Check the results, then empty the Trash to free 2.0 GB." In rare cases, an original is in the Trash but its result couldn't be put in its place, and the summary says what to take out first. With `keep`, it says "40.5 MB smaller" instead of "Saved 40.5 MB", because nothing is freed yet.
- **Anything in the Trash.** converto refuses a target in the Trash, even with `keep`, because emptying the Trash would delete the results too. Move what you want to convert out of there first.
- **If your disk is nearly full**, convert one folder at a time, check the results, and empty the Trash before the next. A photo can need far more room than its own size while it's converted, such as about 600 MB for a 48-megapixel JPEG. converto skips a file if it can tell that it might not fit.
- **In iCloud Drive, Dropbox, and similar**, the changes reach your other devices and anyone you share with.

### What can be lost

**Damage can go unnoticed.** converto leaves a file alone if it can see that part of it is damaged or missing, but not all damage can be found, above all in JPEGs and videos. The result then has the same damage. If you still have the original, you've lost nothing. If it was deleted, so is any chance of repairing it.

**Some details inside files are dropped, and converto doesn't tell you.** From photos:

- **Comments and text notes** inside JPEGs, PNGs, and GIFs.
- **Content credentials**, a record of how a photo was made or edited.
- **The print resolution (DPI)**, which matters most for scans, unless the photo's EXIF details include it. Most cameras put it there.
- **A few caption details.** Some JPEGs hold their caption, keywords, and credits as IPTC, an older kind of label. converto copies those to XMP, the newer kind, but leaves out rarer ones, such as contact details and expiry dates.

A JPEG that becomes a JPEG XL lossless is the exception. It keeps all of these, and `djxl photo.jxl photo.jpg` gives you back exactly the same JPEG.

From videos:

- **Content credentials**, unusual private data that some apps and cameras add, and a few rare kinds of HDR details.
- **A camera's own private data**, if a MOV becomes an MKV. The [Formats](#formats) section says when that happens. The date, the place, and the make and model of the camera are kept.
- **The names of sound and subtitle tracks** in MP4 and MOV files, if converto uses version 7.1 of `ffmpeg`.
- **Hidden data tracks**, such as a phone's motion readings. For these, the summary does say how many videos lost one.

**Names can change.** `beach.jpg` becomes `beach.jxl`, for example. Anything that refers to the original by its name isn't updated and may stop finding it. That includes video projects, photo catalogues, links, and the `beach.jpg.xmp` files that some photo editors make.

### What converto never touches

- **Libraries that belong to an app:** Photos, iMovie, Final Cut, Lightroom, Logic, and similar, even inside the folder you choose. Photos that an app keeps in ordinary folders aren't protected, as with Lightroom Classic, so don't use converto on those folders.
- **Live Photos.** A Live Photo is a photo and a short video with the same name, and both are left alone. converto can't recognise one if the two files have different names, are in different folders, or have both lost the mark that Apple puts inside them.
- **Folders from discs and camcorders**, such as `VIDEO_TS`, `BDMV`, and `AVCHD`.
- **Apps, and your home `Library` folder** on a Mac. You can still choose folders from iCloud Drive, Dropbox, and similar.
- **Hidden files, links, other disks, and Git repositories** inside the folder you choose, and files that have more than one name on the disk (hard links).
- **Raw photos, TIFF, BMP, and AVIF.**

### What converto skips

converto also leaves a file alone if converting it would lose something that matters. The summary counts these files and gives the reasons, such as:

- **Photos that hold more than one picture**, such as brightness data for HDR screens or depth data from portrait mode. Many photos from recent phones do.
- **Motion photos**, which have a short video hidden inside, as some Android phones save.
- **HDR photos**, if you choose WebP.
- **Photos that converto can't be sure of getting right**, because of unusual colours, details that disagree about which way up they go, or captions with accents that it can't read safely.
- **Animated pictures**, except GIFs, which become animated WebPs.
- **WebP and most JPEG XL photos** that have already lost some detail to save space.
- **Some unusual videos**, such as ProRes, HDR10+, 3D, and interlaced ones, which older camcorders and TV recordings use. Ordinary HDR, and the kind of Dolby Vision that iPhones record, are kept.
- **Some edited videos**, if a copy would bring back what was cut, or lose some of the sound or subtitles.
- **Videos with an odd size.** H.265 can't store a video with an odd width or height, so converto skips it. AV1 can, with SVT-AV1 3 or later. Homebrew has a recent enough version, but Debian 13 and Ubuntu 26.04 have 2.3.

A result also has to save enough space. It must take up at most 90% of the original's size, or at most half if the original is already in an efficient format: H.265, AV1, VP9, or HEIC. Otherwise the original stays, and the summary lists it by name.

## Installing

> [!NOTE]
> converto hasn't been released yet, so the Homebrew and download steps below don't work. For now, you have to [build it from source](#build-from-source). It has also hardly been tried on real photos and videos from phones and cameras, so keep your originals.

You need one of these:

- **A Mac with Apple silicon** (M1 or later) and macOS 15 or later. To check, open the Apple menu and choose About This Mac. Intel Macs aren't supported.
- **A Linux computer with an arm64 or x86-64 processor.** To check, run `uname -m`. It should say `aarch64` or `x86_64`.

### Homebrew

This is the easiest way, on both macOS and Linux. If you don't have Homebrew, [install it first](https://brew.sh). Then open a terminal and run:

```sh
brew install brzzdev/tap/converto
```

This also installs the tools that converto needs, so there's nothing else to do.

### Download

First install [the tools converto needs](#the-tools-converto-needs). Then copy all the commands for your system, and run them together. They ask for your password, because they put converto where every user can run it. Nothing appears while you type it.

On a Mac:

```sh
cd "$(mktemp -d)" &&
curl -fLO https://github.com/brzzdev/converto/releases/latest/download/converto-aarch64-apple-darwin.tar.gz &&
tar -xzf converto-aarch64-apple-darwin.tar.gz &&
cd converto-aarch64-apple-darwin &&
sudo mkdir -p /usr/local/bin &&
sudo install converto /usr/local/bin/
```

On Linux, where you may need to install `curl` first, with `sudo apt install curl` on Debian or Ubuntu:

```sh
cd "$(mktemp -d)" &&
curl -fLO "https://github.com/brzzdev/converto/releases/latest/download/converto-$(uname -m)-unknown-linux-musl.tar.gz" &&
tar -xzf "converto-$(uname -m)-unknown-linux-musl.tar.gz" &&
cd "converto-$(uname -m)-unknown-linux-musl" &&
sudo install converto /usr/local/bin/
```

To check that it worked, run `converto --version`.

### Build from source

1. Install [the tools converto needs](#the-tools-converto-needs).
2. Install `curl`, Git, and a C compiler. On a Mac, run `xcode-select --install`. On Debian or Ubuntu, run `sudo apt install build-essential curl git`. Other Linux systems have packages called `curl`, `gcc`, and `git`.
3. Install Rust with the command on [rustup.rs](https://rustup.rs), and then open a new terminal.
4. Run:

   ```sh
   git clone https://github.com/brzzdev/converto.git
   cd converto
   cargo install --locked --path .
   ```

To check that it worked, run `converto --version`.

### The tools converto needs

converto runs other programs to do the converting. If you didn't install it with Homebrew, install them with the command for your system:

| System | Command |
| --- | --- |
| Mac, or Linux with [Homebrew](https://brew.sh) | `brew install ffmpeg jpeg-xl libheif webp` |
| Debian 13, Ubuntu 26.04, or later | `sudo apt install ffmpeg libjxl-tools webp libheif-examples libheif-plugin-libde265` |
| Fedora 44 or later, with [RPM Fusion](https://rpmfusion.org/Configuration) turned on | `sudo dnf install --allowerasing ffmpeg libjxl-utils libwebp-tools libheif-tools libheif-freeworld` |
| Arch | `sudo pacman -S ffmpeg libjxl libwebp-utils libheif` |

On Fedora, `--allowerasing` lets the full `ffmpeg` replace the limited one. The tools in Debian 12 and Ubuntu 24.04 are too old, so use Homebrew there.

On any other system, install these versions or later:

| Tool | Oldest version | Needed for |
| --- | --- | --- |
| `ffmpeg` and `ffprobe` | 7.1, with `libx265` for H.265 and `libsvtav1` for AV1 | Videos. `ffprobe` also checks for Live Photos |
| `cjxl` and `djxl` | 0.11 | JPEG XL |
| `cwebp`, `dwebp`, `gif2webp`, and `webpmux` | 1.5 | WebP, and animated GIFs |
| `heif-dec` | 1.21, with support for reading HEIC | HEIC photos |

If a tool is missing or too old, converto says which one before it converts anything. The exception is `ffprobe` when you convert only photos: without it, converto skips any photo that might be half of a Live Photo.

## Using converto

Type `converto` and a space, drag a folder from your file manager into the terminal, and press Enter. converto includes the folders inside it.

It then asks only the questions that matter for your files. Use the up and down arrow keys to move between the answers, and press Enter to pick the highlighted one. The left arrow key goes back a question. These answers are highlighted to begin with:

| Question | Highlighted answer |
| --- | --- |
| What to convert | Images and videos |
| Files that are only in the cloud | Leave them there |
| Format for photos | JPEG XL |
| Format for videos | H.265 |
| Originals | Move them to the Trash, or keep them if the disk has no Trash |
| Mode | Fast |

**Deleting for good is never highlighted.** If a disk has no Trash and there's nowhere to keep the originals, the highlighted answer is to stop and leave everything as it is.

While it asks about photos, converto tries a few of yours to estimate how much each format would save. If the files that were tried save very different amounts, converto leaves the estimate out. There's no estimate for videos.

After the questions, converto prints your choices as a single command, so that you can run it again without being asked them.

### Options

Each question can also be answered in advance, with an option after the folder:

| Option | Choices |
| --- | --- |
| `--only` | `images` or `videos`. In a script, converto converts both if you leave this out |
| `--cloud` | `leave` or `download`. Whether to download files that are only in the cloud. converto doesn't remove them from your Mac afterwards. Mac only |
| `--images` | `jxl`, `webp`, or `jxl-lossless`. See [Formats](#formats) |
| `--videos` | `h265` or `av1`. See [Formats](#formats) |
| `--originals` | `trash`, `keep`, or `delete`. See [What happens to the originals](#what-happens-to-the-originals) |
| `--mode` | `fast` or `gentle`. See [Fast and gentle](#fast-and-gentle) |

Two more options are never asked about:

| Option | What it does |
| --- | --- |
| `--no-subfolders` | Leaves out the folders inside the one you chose |
| `--dry-run` | Lists what converto would try with each file, and changes nothing |

### Formats

| Photos | |
| --- | --- |
| `jxl` | JPEG XL. Opens in Apple's own apps and most new browsers, but not in many other apps yet |
| `webp` | WebP. Opens almost everywhere |
| `jxl-lossless` | JPEG XL lossless. Keeps every pixel exactly, but usually saves less |

Screenshots of text can make much smaller JPEG XLs with version 0.12 or later of `cjxl`. Homebrew has that, but Debian 13 and Ubuntu 26.04 have 0.11.

| Videos | |
| --- | --- |
| `h265` | H.265, also called HEVC. Plays on almost any recent device |
| `av1` | AV1. Much faster to convert and often about the same size, but needs a newer device to play well |

converto reads these files:

- **Photos:** JPEG, PNG, GIF, WebP, HEIC, and JPEG XL. Animated GIFs become animated WebPs, whichever format you choose.
- **Videos:** MP4, MOV, MKV, WebM, AVI, WMV, FLV, 3GP, and MPEG. A video becomes an MP4 if that can hold everything in it, and Apple's own apps could play its sound. Otherwise it becomes an MKV, which QuickTime can't open. An MKV stays an MKV. Sound, subtitles, and cover art are copied unchanged.

### Fast and gentle

Converting videos can take hours. `fast` finishes soonest, but may slow down other heavy work. `gentle` lets other programs go first, and took about three to four times as long in tests on a Mac. The results are the same.

On Linux, `gentle` doesn't help across separate logins, such as when someone uses the desktop while you run converto over SSH. It may not help programs in your other terminal windows either. On a Mac, use `fast` if a tool that you didn't get from Homebrew doesn't start.

### Stopping and running again

- **Ctrl+C** stops converto. **Ctrl+Z** pauses it, and typing `fg` carries on.
- **converto tries to keep a Mac awake while it converts files.** It still sleeps if you close the lid. Linux may go to sleep if it's set to.
- **Run the same command again to do the rest.** If you kept the originals, the ones already converted are passed over. If you didn't, it passes over most converted photos, but tries videos again, and converts one a second time only if that halves its size. Files that didn't shrink enough are tried again too.
- **If you kept the originals and want another format**, move or delete the earlier results first. converto uses a `(converted)` folder even if you made it yourself, so check it for files of your own before you delete it.

## More details

### Where it's been tested

Every change is tested on these systems:

- macOS 15, 26, and 27 on Apple silicon, with the tools from Homebrew
- Debian 13 on x86-64, with its own packages
- Ubuntu 26.04 on arm64, with its own packages

Any other Linux system on arm64 or x86-64 should work if its tools are new enough, but hasn't been tested. That includes the Fedora and Arch commands above.

### Tab completion

With tab completion, pressing Tab fills in converto's options as you type. If you installed converto with Homebrew, you already have it, though you may need to [turn it on](https://docs.brew.sh/Shell-Completion).

Otherwise, start in the folder you built converto in. If you downloaded it, use the same terminal window straight after the download steps, or run those steps again first. Then run the commands for your shell. `echo $SHELL` says which one you have.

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

### Using it in a script

In a script, nobody can answer questions, so `--images`, `--videos`, `--originals`, and `--mode` are required. With `--only`, leave out the option for the other kind. If some files are only in the cloud, `--cloud` is required too. A dry run doesn't need `--mode`. For example:

```sh
converto ~/Pictures/Holiday --only images --images webp --originals keep --mode gentle
```

converto ends with one of these exit codes:

| Code | Meaning |
| --- | --- |
| 0 | It finished, and no file failed |
| 1 | Something other than the command needs fixing, such as a missing tool or a disconnected disk. Some files may already be converted |
| 2 | The command needs changing, and nothing was converted |
| 3 | It finished, but some files failed |
| 130, 129, or 143 | It was stopped by Ctrl+C, a closed terminal, or a request to quit |

## Licence

[AGPL-3.0-or-later](LICENSE)
