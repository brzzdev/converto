# converto

converto helps a folder of photos and videos take up less space. It converts each file to a newer format that needs fewer bytes for much the same picture, and keeps the new file only if it saves enough space to be worth it.

It runs in the terminal, on macOS and Linux. You give it a folder, or a single file, and it asks a few questions before it starts:

```sh
converto ~/Pictures/Holiday
```

How much you save depends on your files. converto leaves many files alone, including your Photos library, and many photos that come straight from a recent phone.

Below, an **original** is your file as it was, and a **result** is the new file made from it.

## What happens to your files

In short:

- **Most conversions lose a little detail**, and some details inside files are dropped. Both are explained below.
- **Your originals go to the Trash** unless you choose otherwise. The Trash isn't a safe place to keep them: some computers empty it by themselves, often after 30 days.
- **If a result fails any check, its original is left alone.**
- **Back up anything you couldn't bear to lose** before you start, as you would with any program that changes your files.

### Try it safely first

See what converto would try with each file, without changing anything. It can't know in advance which results will save enough space, or notice everything that would make it skip a file:

```sh
converto ~/Pictures/Holiday --dry-run
```

It may ask what to do with your files, as a real run would, but your answers change nothing. It then prints a command with those answers. That's for a real run, so running it does convert your files.

Then convert the folder but keep the originals. The results go in a folder beside it, `Holiday (converted)`, so you can compare them:

```sh
converto ~/Pictures/Holiday --originals keep
```

**Don't then delete the whole `Holiday` folder.** The new folder holds only the results. Everything else is still only in `Holiday`: the photos and videos that converto left alone, and any other files. Delete only the originals whose results you've checked.

### How the results look

The JPEG XL and WebP settings for photos, and the H.265 and AV1 settings for videos, aim for high quality. The results still aren't exact copies, and you may see a difference in some files. Look closely at a few before you get rid of any originals.

Only one choice keeps every pixel of your photos: JPEG XL lossless. Videos always lose a little detail.

### What converto promises

- **Nothing is overwritten.** If another file already has the name a result would get, converto uses a different name or leaves the original alone. Don't let other programs change files in the folder while converto is working on it.
- **An original isn't moved or deleted until its result has passed every check.** For example, a photo's result has to open in full, and have the same width and height. A video's result has to have the same width, height, and length, and all the sound and subtitle tracks.
- **If there's any doubt, the original is left alone.** The summary at the end says why, and the other files carry on.
- **Stopping early is safe.** You can press Ctrl+C at any time, and converto tidies up after itself. If converto crashes, run it again on the same folder. Before it asks anything, it finishes or undoes whatever was cut short. That can include deleting an original that the earlier run was told to delete, even if you'd choose to keep originals now. With `--dry-run`, it repairs nothing, and only says that something was left behind.
- **After a crash, run converto again before you empty the Trash, and read what it says.** Until then, the only copy of a file may be in the Trash, or in a hidden folder called `.converto`. converto can't repair everything. If it says that something couldn't be repaired, follow what it says, and get back any file you need, before you empty the Trash or delete that folder.

A result keeps its original's modification date and permissions, and on a Mac its creation date, Finder tags, and comments. The usual details inside the file, such as when and where a photo was taken, are kept as well, apart from [the ones listed below](#what-can-be-lost).

### What happens to the originals

converto asks what to do with them. You can also choose with `--originals`.

| Choice | What happens | When space is freed |
| --- | --- | --- |
| `trash` | Each original moves to the Trash, and its result takes its place | Only once the Trash is emptied |
| `keep` | Originals stay where they are. Results go in a folder beside yours, such as `Holiday (converted)`, or beside a single file as `clip (converted).mp4`. If you choose a whole disk, that folder goes inside it | Only once you delete the originals yourself |
| `delete` | Each original is deleted for good, and its result takes its place | Straight away |

- **To get an original back**, move it out of the Trash into a different folder. Its result stays where it was, and may have the same name. Don't wait too long: a Mac deletes files from iCloud Drive after 30 days in the Trash, and can be set to do the same with every file.
- **`delete` can't be undone.** If a result turns out to have lost something you wanted, the original is gone. converto offers it only where it can't use a Trash, as on some USB sticks and network drives.
- **Read the summary before you empty the Trash.** In rare cases, an original has moved to the Trash but its result couldn't be put in its place. The summary says so, and tells you where both are. Take that original out before you empty the Trash.
- **If your disk is nearly full**, convert one folder at a time. Check the results, and then empty the Trash before the next. converto tries to leave some space free, and skips a file if it can tell that it might not fit. On some network drives it can't tell.
- **In iCloud Drive, Dropbox, and similar**, the changes reach your other devices, and anyone you share the folder with.

### What can be lost

**Damage can go unnoticed.** converto leaves a photo or video alone if it can see that it's cut short, or if the tools that read it report an error. Some damaged photos and videos still open without an error, though, and converto can't tell. The result then has the same damage. If you kept the original, or it's still in the Trash, you've lost nothing. If it was deleted, its exact contents are gone, and so is any chance of repairing them.

**Some details inside files can be dropped, and converto doesn't tell you.** From photos:

- **Captions stored as IPTC**, an older way of adding a caption to a JPEG. They can be lost if you choose WebP or JPEG XL, but not JPEG XL lossless. Many apps store the same caption in a newer way too, and that copy is kept.
- **Comments and text notes** inside PNGs and GIFs, and inside JPEGs unless you choose JPEG XL lossless.
- **Content credentials**, a record of how a photo was made or edited. Only a JPEG that becomes a JPEG XL lossless is sure to keep them.
- **The print resolution (DPI)**, which matters most for scans. It's kept if the photo's EXIF details include it, as they do in most photos from cameras. JPEG XL lossless keeps it for every JPEG.
- **Very large details**, of several megabytes.

From videos:

- **Content credentials**, and unusual private data that some apps and cameras add.
- **A camera's own private data**, if a MOV becomes an MKV. The [Formats](#formats) section says when that happens. The date, the place, and the make and model of the camera are kept.
- **The names of sound and subtitle tracks** in MP4 and MOV files, if converto uses version 7.1 of `ffmpeg`. Newer versions keep them.
- **A few rare kinds of HDR details**, including HDR10+ if it's stored in an unusual way.

Some videos also hold a hidden track of data, such as a phone's motion readings. That's dropped too, and the summary says how many videos lost one.

**Names can change.** `beach.jpg` becomes `beach.jxl`, for example. Anything that refers to the original by its name isn't updated and may stop finding it. That includes video projects, links, the `beach.jpg.xmp` files that some photo editors make, and catalogues such as Lightroom Classic's.

### What converto never touches

- **Libraries that belong to an app:** Photos, iMovie, Final Cut, Lightroom, Logic, and similar. Your Photos library is safe even if it's inside the folder you choose. Photos that an app keeps in ordinary folders aren't protected, though, as with Lightroom Classic. Don't use converto on those folders.
- **Live Photos.** A Live Photo is a photo and a short video with the same name, and both are left alone. converto finds them by their names and by a mark that Apple puts inside them. It can't recognise one if the two files have different names, are in different folders, or have both lost the mark.
- **Folders from discs and camcorders**, such as `VIDEO_TS`, `BDMV`, and `AVCHD`.
- **Apps, and your home `Library` folder** on a Mac. Folders from iCloud Drive, Dropbox, and similar are the exception, and you can choose those.
- **Hidden files and folders**, unless you choose one yourself.
- **Links inside the folder you choose**, and files that have more than one name on the disk (hard links). If you choose a link itself, converto follows it.
- **Other disks** that show up inside the folder you choose.
- **Git repositories** inside the folder you choose, where programmers keep their work.
- **Raw photos, TIFF, BMP, and AVIF.**

### What converto skips

converto also leaves a file alone if converting it would lose something that matters. The summary counts these files and gives the reasons. The most common are:

- **Photos that hold more than one picture**, such as brightness data for HDR screens or depth data from portrait mode. Many photos from recent phones do.
- **Motion photos**, which are photos with a short video hidden inside, as some Android phones save.
- **HDR photos, and some with unusual colours**, if you choose WebP, which can't store them.
- **Animated pictures**, except GIFs, which become animated WebPs.
- **WebP and most JPEG XL photos** that have already lost some detail to save space.
- **Some unusual videos**, such as ProRes, HDR10+, 3D, and interlaced ones, which older camcorders and TV recordings use. Ordinary HDR, and the kind of Dolby Vision that iPhones record, are kept.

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
2. Install `curl`, Git, and a C compiler. On a Mac, run `xcode-select --install`, which is all you need. On Debian or Ubuntu, run `sudo apt install curl gcc git`. Other Linux systems have packages with the same names.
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

On Fedora, `--allowerasing` lets the full `ffmpeg` take the place of the limited one that Fedora comes with.

The tools in Debian 12 and Ubuntu 24.04 are too old. Use Homebrew there.

On any other system, install these versions or later:

| Tool | Oldest version | Needed for |
| --- | --- | --- |
| `ffmpeg` and `ffprobe` | 7.1, with `libx265` for H.265 and `libsvtav1` for AV1 | Videos. `ffprobe` also checks for Live Photos |
| `cjxl` and `djxl` | 0.11 | JPEG XL |
| `cwebp`, `dwebp`, `gif2webp`, and `webpmux` | 1.5 | WebP, and animated GIFs |
| `heif-dec` | 1.21, with support for reading HEIC | HEIC photos |

If a tool is missing or too old, converto says which one before it converts anything. The exception is `ffprobe` when you convert only photos. Without it, converto skips any photo that has the same name as a video, because the two might be a Live Photo.

## Using converto

Type `converto` and a space, drag a folder from your file manager into the terminal, and press Enter. converto includes the folders inside it.

It then asks only the questions that matter for your files. Use the up and down arrow keys to move between the answers, and press Enter to pick the highlighted one. The left arrow key goes back a question. These answers are highlighted to begin with:

| Question | Highlighted answer |
| --- | --- |
| What to convert | Photos and videos |
| Files that are only in the cloud | Leave them there |
| Format for photos | JPEG XL |
| Format for videos | H.265 |
| Originals | Move them to the Trash, or keep them if the disk has no Trash |
| Mode | Fast |

If there's only one thing converto can do with the originals, it does that without asking, unless that's to delete them. It always asks before it deletes anything, unless you used `--originals delete`.

If a disk has no Trash and there's nowhere to keep the originals, the only answer left is to delete them for good. If you don't want that, press Ctrl+C instead of Enter. None of your files have been converted at that point.

After the questions, converto prints your choices as a single command, so that you can run it again without being asked them. That includes deleting originals, if that's what you chose.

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

| Videos | |
| --- | --- |
| `h265` | H.265, also called HEVC. Plays on almost any recent device |
| `av1` | AV1. Much faster to convert and often about the same size, but needs a newer device to play well |

converto reads these files:

- **Photos:** JPEG, PNG, GIF, WebP, HEIC, and JPEG XL. Animated GIFs become animated WebPs, whichever format you choose.
- **Videos:** MP4, MOV, MKV, WebM, AVI, WMV, FLV, 3GP, and MPEG. A video becomes an MP4 if Apple's own apps could then play its sound, and nothing in it would be lost. Its sound, subtitles, and cover art are copied unchanged. Otherwise it becomes an MKV, which QuickTime can't open. If neither can hold them, the video is skipped. An MKV stays an MKV.

### Fast and gentle

Converting videos can take hours. `fast` finishes soonest, but may slow down other heavy work. `gentle` lets other programs go first, and took about three to four times as long in tests on a Mac. The results are the same.

On Linux, `gentle` doesn't help across separate logins, such as when someone uses the desktop while you run converto over SSH. It may not help programs in your other terminal windows either.

On a Mac, `gentle` doesn't work with tools that need a setting whose name starts with `DYLD_`. The ones from Homebrew don't need one. If a tool doesn't start, use `fast`.

### Stopping and running again

- **Ctrl+C** stops converto. **Ctrl+Z** pauses it, and typing `fg` carries on.
- **converto tries to keep a Mac awake while it converts files.** It still sleeps if you close the lid. Linux may go to sleep if it's set to.
- **Run the same command again to do the rest.** If you kept the originals, the ones already converted are passed over. If you didn't, converto sees each result as a file like any other. It passes over most converted photos, but tries videos again, and converts one a second time only if that halves its size.
- **converto doesn't remember which files didn't shrink enough**, so it tries those again too.
- **If you kept the originals and want another format**, move the results out of the `(converted)` folder first, or delete them. converto uses a folder with that name even if you made it yourself, so check for files of your own before you delete it. For a single file, move or delete its earlier result, such as `clip (converted).mp4`.

## More details

### Where it's been tested

Every change is tested on these systems:

- macOS 15, 26, and 27 on Apple silicon, with the tools from Homebrew
- Debian 13 on x86-64, with its own packages
- Ubuntu 26.04 on arm64, with its own packages

Any other Linux system on arm64 or x86-64 should work if its tools are new enough, but hasn't been tested. That includes the Fedora and Arch commands above.

### Tab completion

With tab completion, pressing Tab fills in converto's options as you type. If you installed converto with Homebrew, you already have it, though you may need to [turn it on](https://docs.brew.sh/Shell-Completion).

If you downloaded converto, use the same terminal window straight after the download steps, because it's already in the right folder. If you've closed it, run those steps again first. If you built converto, go to the `converto` folder that you cloned.

Then run the commands for your shell, which is the program that reads what you type in the terminal. `echo $SHELL` says which one you have.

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

In a script, where nobody can answer questions, these are required: `--images`, `--videos`, `--originals`, and `--mode`. `--only images` makes `--videos` unnecessary, and `--only videos` makes `--images` unnecessary. If some files are only in the cloud, `--cloud` is required too. A dry run doesn't need `--mode`. For example:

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
