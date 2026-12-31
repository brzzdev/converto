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

- **Most conversions lose a little detail.** You may see a difference in some files, so look closely at a few before you get rid of any originals. Only JPEG XL lossless, which BMPs and TIFFs become unless you choose otherwise, keeps every pixel of your photos. Videos always lose something.
- **The new files may not open everywhere.** JPEG XL, the usual choice for photos, doesn't open in many apps yet. WebP opens almost everywhere.
- **Some details inside files are dropped**, such as comments. [What can be lost](#what-can-be-lost) lists them.
- **Your originals go to the Trash** unless you choose otherwise. Don't store them there: some computers empty the Trash by themselves, often after 30 days.
- **Back up anything you couldn't bear to lose** before you start.

### Try it safely first

See what converto would try with each file, without changing anything:

```sh
converto ~/Pictures/Holiday --dry-run
```

It can't know in advance which results will save enough space, or find every damaged file. It may ask questions, but your answers change nothing. If it then prints a command, that's for a real run, which does convert your files.

Next, convert the folder but keep the originals. The results go in a folder beside it, `Holiday (converted)`, so you can compare them:

```sh
converto ~/Pictures/Holiday --originals keep
```

**Don't then delete the whole `Holiday` folder.** The new folder holds only converted files, and everything else is still only in `Holiday`. Delete only the originals whose results you've checked.

### What converto promises

- **Nothing is overwritten.** If another file already has a result's name, converto uses a different name or leaves the original alone. Don't let other programs change files in the folder while converto is working on it.
- **An original isn't moved or deleted until its result has passed every check.** A photo's result has to open in full, at the same size and the same way up. A video's has to have the same size and length, and all the sound and subtitles. When a BMP, JPEG, PNG, TIFF, or WebP becomes a JPEG XL lossless, converto also checks that nothing in the picture has changed. It decodes a BMP or TIFF in two separate ways first, and skips it if they don't match exactly.
- **If there's any doubt, the original is left alone.** The summary at the end says why, and the other files carry on.
- **A file that isn't converted isn't changed**, with one exception. If its extension is wrong, converto can [correct that](#wrong-extensions), but only if you tell it to.
- **Stopping early is safe.** Press Ctrl+C at any time, and converto tidies up after itself. Files that it has already converted stay converted.
- **After a crash, run converto on the same folder again before you empty the Trash.** Until then, the only copy of a file may be in the Trash, or in a hidden folder called `.converto`. Before it asks anything, converto finishes or undoes whatever was cut short, which can include deleting an original as you told the earlier run to. A dry run doesn't repair anything. If converto can't repair something, do what it says before you empty the Trash or delete that folder.

A result keeps its original's modification date, its permissions where the disk allows, and on a Mac its creation date, Finder tags, and Finder comments. When and where a photo was taken, and most other details inside it, are kept too, apart from [the ones listed below](#what-can-be-lost).

### What happens to the originals

| Choice | What happens | When space is freed |
| --- | --- | --- |
| `trash` | Each original moves to the Trash, and its result takes its place | Only once the Trash is emptied |
| `keep` | Originals stay where they are. Results go in a folder beside yours, such as `Holiday (converted)`, or beside a single file as `clip (converted).mp4`. For a whole disk, the folder goes inside it | Only once you delete the originals yourself |
| `delete` | Each original is deleted for good, and its result takes its place | Straight away |

- **To get an original back**, move it out of the Trash into a different folder, because its result may have the same name. A Mac deletes files from iCloud Drive after 30 days in the Trash, and can be set to do the same with every file.
- **`delete` can't be undone.** converto offers it only where it can't use a Trash, as on some USB sticks and network drives.
- **Read the summary before you empty the Trash.** It usually says "Check the results, then empty the Trash to free 2.0 GB." In rare cases, an original is in the Trash but its result couldn't be put in its place, and the summary says what to take out first. With `keep`, it says "40.5 MB smaller" instead of "Saved 40.5 MB", because nothing is freed yet.
- **Anything in the Trash.** converto refuses a target in the Trash, even with `keep`, because emptying the Trash would delete the results too. Move what you want to convert out of there first.
- **If your disk is nearly full**, convert one folder at a time, check the results, and empty the Trash before the next. While it's converted, a photo can need far more room than its own size, such as about 600 MB for a 48-megapixel JPEG. converto skips files that it can tell might not fit.
- **In iCloud Drive, Dropbox, and similar**, the changes reach your other devices and anyone you share with.

### What can be lost

**Damage can go unnoticed.** converto leaves a file alone if it can see that part of it is damaged or missing, but not all damage can be found, above all in JPEGs and videos. The result then has the same damage, and once the original is gone, so is any chance of repairing it.

**Some details inside files are dropped, and converto doesn't tell you.** From photos:

- **Comments and text notes** inside JPEGs, PNGs, and GIFs.
- **Content credentials**, a record of how a photo was made or edited.
- **What Photoshop stores for its own use**, such as guides and paths.
- **The print resolution (DPI)**, which matters most for scans, unless the photo's EXIF details include it. Most cameras put it there. A BMP or TIFF always keeps it.
- **A few caption details.** converto copies captions, keywords, and credits from the older kind of label (IPTC) to the newer one (XMP), but not rarer ones, such as contact details and expiry dates. If a photo has both kinds and they differ, only the XMP one is kept, but a TIFF like that is skipped. A PNG's IPTC captions are dropped.

A JPEG that becomes a JPEG XL lossless is the exception. It keeps all of these, and `djxl photo.jxl restored.jpg` gives you back exactly the same JPEG, as long as you don't convert the JPEG XL again. Use a new name, because `djxl` overwrites a file that's already there.

From videos:

- **Content credentials**, a few rare kinds of HDR details, and private data that some apps and cameras add. That can include a camcorder's recording date.
- **A camera's own private data**, if the video becomes an MKV. The date, the place, and the camera's make and model are kept. See [Formats](#formats) for when that happens.
- **The names of sound and subtitle tracks** in MP4 and MOV files, if converto uses version 7.1 of `ffmpeg`.
- **A date before 1970**, if a MOV or MP4 becomes an MKV. `ffmpeg` can't tell those from newer dates that a few cameras store in an unusual way, so converto leaves out both kinds rather than risk a wrong one. An MP4 keeps them.
- **The language and country that chapter names are labelled with**, in an MKV or WebM. The names themselves are kept.
- **Some tags in an MKV or WebM.** If a tag is there more than once, such as one for each actor, only one of them is kept. The result also doesn't say which tags are for an episode and which are for its whole series, and it can lose the title of the series. The video's own title is kept.
- **The languages in an AVI, and the region of those in a WMV.** In a WMV, Brazilian Portuguese becomes just Portuguese, for example, and Chinese loses its label. Other videos keep theirs.
- **Hidden data tracks**, such as a phone's motion readings or an action camera's GPS route. For these, the summary does say how many videos lost one.

**Names can change.** `beach.jpg` becomes `beach.jxl`, for example. Anything that refers to the original by its name isn't updated and may stop finding it. That includes video projects, photo catalogues, links, and the `beach.jpg.xmp` files that some photo editors make.

### What converto leaves alone

- **Libraries that belong to an app:** Photos, iMovie, Final Cut, Lightroom, Logic, and similar, even inside the folder you choose. Photos that an app keeps in ordinary folders aren't protected, as with Lightroom Classic, so don't use converto on those folders.
- **Live Photos.** A Live Photo is a photo and a short video with the same name, and both are left alone. converto can't recognise one if the two files have different names, are in different folders, or have both lost the mark that Apple puts inside them.
- **Folders from discs and camcorders**, such as `VIDEO_TS`, `BDMV`, and `AVCHD`.
- **Apps, and your home `Library` folder** on a Mac. You can still choose folders from iCloud Drive, Dropbox, and similar.
- **Hidden files, links, other disks, and Git repositories** inside the folder you choose, and files that have more than one name on the disk (hard links).
- **Raw photos and AVIF.** converto goes by what's inside a file, so it leaves these alone even if they have another extension, such as a raw photo named `photo.jpeg`.

### What converto skips

converto also leaves a file alone if converting it would lose something that matters. The summary counts these files and gives the reasons, and `--dry-run` names most of them. They include:

- **Photos that hold more than one picture**, such as brightness data for HDR screens or depth data from portrait mode. Many photos from recent phones do.
- **Motion photos**, which have a short video hidden inside, as some Android phones save.
- **Photos that converto can't be sure of getting right**, because of unusual colours, details that disagree about which way up they go, captions with accents that it can't read safely, or captions and other details that are split up, stored twice with differences, or extremely long.
- **Photos with some unusual colour profiles, unless you choose WebP.** Most are for printers. macOS can't open a JPEG XL that keeps one.
- **TIFFs that aren't one ordinary picture.** converto skips those with several pages or pictures, layers, tiles, a JPEG inside, CMYK or other print colours, floating-point colours, or any extra channel except ordinary transparency in a colour picture. It also skips those with more than about 268 million pixels, and those with details that it can't be sure of keeping, such as places on a map (GeoTIFF) and the private data of most cameras. It skips colour ones with a printer's profile, or a profile with lookup tables, unless they become WebPs, because macOS can't open some of their JPEG XLs.
- **BMPs that converto can't be sure of decoding exactly.** It converts those with 24 bits a pixel, uncompressed ones with a palette, and the usual kind with 32 bits. It skips those with 16 bits a pixel, run-length encoding, a colour profile, an unusual order of colours, or a layout from OS/2, and any with a fourth channel that may be opacity or mean nothing. It also skips those with more than about 268 million pixels, and any that are even one byte shorter than they say.
- **Photos with 16 bits a channel, if they'd become WebPs**, because a WebP can't hold them in full. Many scans saved as TIFFs are like that.
- **Animated pictures** other than GIFs, and **HDR photos** if you choose WebP.
- **WebP and most JPEG XL photos** that have already lost some detail to save space.
- **Some unusual videos**, such as ProRes, HDR10+, 3D, and interlaced ones, which older camcorders and TV recordings use. Ordinary HDR, and the kind of Dolby Vision that iPhones record, are kept.
- **Some edited videos**, if a copy would bring back what was cut, or lose some of the sound or subtitles.
- **Several videos joined into one file**, because `ffmpeg` can miss all but the first.
- **Videos whose picture changes partway**, such as its size, its rotation, or the shape of its pixels. The result could show part of it stretched or on its side.
- **MKVs with unusual chapters**, such as nested or hidden ones, several versions of them, or ones that play the video in another order or with part of another file.
- **MKVs that another one plays**, such as an opening that several episodes share. converto finds out only if both are in the same folder and it can read the other one without downloading it.
- **WMVs with several sound tracks that may be in the same language**, because a copy couldn't say which region each is for.
- **Videos with an odd size.** H.265 can't store a video with an odd width or height, so converto skips it. AV1 can, with SVT-AV1 3 or later. Homebrew has a recent enough version, but Debian 13 and Ubuntu 26.04 have 2.3.

If a file that converto leaves alone has the wrong extension, the summary says what it really is, such as "10 files named .jpeg are really .dng", and `--dry-run` names each one. converto can't always tell a TIFF from a raw photo, and says so when it isn't sure. It can also [correct the extension](#wrong-extensions).

A result also has to save enough space. It must take up at most 90% of the original's size, or at most half if the original is already in an efficient format: H.265, AV1, VP9, or HEIC. Otherwise the original stays, and the summary lists it by name.

### Wrong extensions

Some files have the wrong extension, such as a raw photo in the DNG format that's named `photo.jpeg`. If converto finds any that it can correct, it asks whether to rename them. This is the only time that it changes a file it doesn't convert.

- **Only the extension changes**, so `photo.jpeg` becomes `photo.dng`. What's inside the file, its dates, its permissions, and its Finder tags stay the same.
- **Other apps may lose track of the file.** Photo catalogues, edits, and links that use the old name may stop finding it. That's why the highlighted answer is to leave the names alone.
- **Files are renamed last**, after everything else is converted. If you stop converto partway, each file has either its old name or its new one.

Even if you say yes, a file keeps its name if:

- converto isn't sure what the extension should be. It never renames a WMV, for example, or a video that it can't read or finds is cut short.
- The disk can't rename a file without the risk of replacing another. On a Mac, that includes exFAT disks, such as many USB sticks and memory cards.
- Another file already has the new name, or the new name would be too long.
- Another file has the same name with a different ending, such as the video of a Live Photo, or edits in `photo.xmp`, `photo.jpeg.xmp`, or `photo_01.jpeg.xmp`. The two may belong together. That includes edits that Capture One and Nikon's apps keep in a folder beside the photo. It also includes the details that Google Photos exports. An edited copy counts as belonging with the details of the photo it came from, so `photo-edited.jpeg` keeps its name beside `photo.jpeg.json`.
- Another file already goes with the new name, such as edits in `photo.dng.xmp`.
- It's one that converto [leaves alone](#what-converto-leaves-alone) because of where it is, or it's only in the cloud.

The summary says how many files were renamed. It also names those that weren't, and why.

## Installing

> [!NOTE]
> converto is new, so keep your originals until you've checked the results.

You need one of these:

- **A Mac with Apple silicon** (M1 or later) and macOS 15 or later. To check, open the Apple menu and choose About This Mac. Intel Macs aren't supported.
- **A Linux computer with an arm64 or x86-64 processor.** To check, run `uname -m`. It should say `aarch64` or `x86_64`.

### Homebrew

This is the easiest way, on both macOS and Linux. If you don't have Homebrew, [install it first](https://brew.sh). Then open a terminal and run:

```sh
brew install brzzdev/tap/converto
```

This also installs the tools that converto needs, so on a Mac there's nothing else to do. On Linux, Homebrew also needs a C compiler. If it says "No developer tools installed", run `sudo apt install build-essential` on Debian or Ubuntu, or install your system's `gcc` package, and then try again.

### Download

First install [the tools converto needs](#the-tools-converto-needs). Then copy all the commands for your system, and run them together. They ask for your password, and nothing appears while you type it.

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

However you installed converto, run `converto --version` to check that it worked.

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
| `ffmpeg` and `ffprobe` | 7.1, with `libx265` for H.265 and `libsvtav1` for AV1 | Videos, BMPs, and TIFFs. `ffprobe` also checks for Live Photos |
| `cjxl` and `djxl` | 0.11 | JPEG XL |
| `cwebp`, `dwebp`, `gif2webp`, and `webpmux` | 1.5 | WebP, and animated GIFs |
| `heif-dec` | 1.21, with support for reading HEIC | HEIC photos |

If converto can't do without a tool that's missing or too old, it says which one before it converts anything.

## Using converto

Type `converto` and a space, drag a folder into the terminal, and press Enter. converto includes the folders inside it.

It then asks only the questions that matter for your files. Use the up and down arrow keys to move between the answers, Enter to pick the highlighted one, and the left arrow key to go back. In this table, the answer that's highlighted to begin with comes first. To answer a question in advance, put its option after the folder:

| Question | Option | Answers |
| --- | --- | --- |
| What to convert | `--only` | Both, `images`, or `videos`. There's no option for both, but converto doesn't ask if you give `--videos` and either `--images` or `--tiffs-and-bmps` |
| Files that are only in the cloud, on a Mac | `--cloud` | `leave` or `download`. converto doesn't remove the downloaded copies afterwards |
| Format for photos | `--images` | `jxl`, `webp`, or `jxl-lossless`. See [Formats](#formats) |
| Format for TIFFs and BMPs, which are asked about separately | `--tiffs-and-bmps` | `jxl-lossless`, `jxl`, or `webp`. See [TIFFs and BMPs](#tiffs-and-bmps) |
| Format for videos | `--videos` | `h265` or `av1`. See [Formats](#formats) |
| Originals | `--originals` | `trash`, `keep`, or `delete`. If the disk has no Trash, `keep` is highlighted. See [What happens to the originals](#what-happens-to-the-originals) |
| Files with the [wrong extension](#wrong-extensions) | `--misnamed` | `leave` or `rename` |
| Mode | `--mode` | `fast` or `gentle`. See [Fast and gentle](#fast-and-gentle) |

Two more options are never asked about. `--no-subfolders` leaves out the folders inside the one you chose, and `--dry-run` lists what converto would try, without changing anything.

**Deleting for good is never highlighted to begin with.** If a disk has no Trash and there's nowhere to keep the originals, the highlighted answer is to stop and leave everything as it is. If you go back, though, the answer you gave before is highlighted.

While it asks about photos, or about TIFFs and BMPs, converto tries a few of yours to estimate how much each format would save. If the files that were tried save very different amounts, converto leaves the estimate out. There's no estimate for videos.

**Converting starts as soon as you answer the last question.** converto also prints your choices as a single command, so that you can run it again without being asked them.

### Formats

| Photos | |
| --- | --- |
| `jxl` | JPEG XL. Opens in Apple's own apps and most new browsers, but not in many other apps yet |
| `webp` | WebP. Opens almost everywhere |
| `jxl-lossless` | JPEG XL lossless. Keeps every pixel exactly, but usually saves less |

Screenshots of text can be much smaller as either kind of JPEG XL with version 0.12 or later of `cjxl`. Homebrew has that, but Debian 13 and Ubuntu 26.04 have 0.11.

| Videos | |
| --- | --- |
| `h265` | H.265, also called HEVC. Plays on almost any recent device |
| `av1` | AV1. Much faster to convert and often about the same size, but needs a newer device to play well |

converto reads these files:

- **Photos:** JPEG, PNG, GIF, WebP, HEIC, JPEG XL, and ordinary BMP and TIFF. Animated GIFs become animated WebPs, whichever format you choose. BMPs and TIFFs have [a question of their own](#tiffs-and-bmps).
- **Videos:** MP4, MOV, MKV, WebM, AVI, WMV, FLV, 3GP, and MPEG. A video becomes an MP4 if that can hold everything in it, and Apple's own apps could play its sound. Otherwise it becomes an MKV, which QuickTime can't open. An MKV stays an MKV. Sound, subtitles, and cover art are copied unchanged.

### TIFFs and BMPs

A TIFF is often the only full copy of a scan or an edited photo. That's why converto asks about TIFFs and BMPs separately, and why the highlighted answer is JPEG XL lossless, which keeps every pixel. The other two save much more space, but lose a little detail. WebP also can't hold 16 bits a channel, so converto skips files like that if you choose it.

converto asks only if it finds any that it can convert. `--images` doesn't apply to them. If nobody can answer and you leave out `--tiffs-and-bmps`, they become JPEG XL lossless. If you haven't chosen a format for them and a tool that they need is missing, they're skipped, and everything else is still converted.

converto puts a small mark in each JPEG XL lossless that it makes from a TIFF or BMP. If you run it on the same folder again, it treats those files as TIFFs and BMPs too:

- **They're left alone** if you leave out `--tiffs-and-bmps` or choose `jxl-lossless`, whatever you choose for your other photos.
- **To make them smaller**, choose `jxl` or `webp` for TIFFs and BMPs. They then lose a little detail. That applies to every marked file in the folder, not only to TIFFs and BMPs that you've added since.
- **Another app may remove the mark** when it saves the file. converto then treats it like any other photo, so `--images jxl` or `--images webp` can make it lose detail. If it's your only full copy, keep it in a folder that you don't use converto on.

The mark changes nothing in the picture or its details, and other apps ignore it. Any other JPEG XL lossless counts as an ordinary photo.

### Fast and gentle

Converting videos can take hours. `fast` finishes soonest, but may slow down other heavy work. `gentle` lets other programs go first, and took about three to four times as long in tests on a Mac. The results are the same.

On Linux, `gentle` doesn't help across separate logins, such as when someone uses the desktop while you run converto over SSH. It may not help programs in your other terminal windows either. On a Mac, use `fast` if a tool that you didn't get from Homebrew doesn't start.

### Large videos and memory

A 4K video takes about 8 GB of memory to convert, and a 1080p one takes about 2.5 GB. If your computer has too little for that, such as 8 GB in all, converto does three things, none of which makes a result worse:

- **It uses less memory.** AV1 for a 4K video then takes about 4 GB, but about twice as long. H.265 can't save more than a little.
- **It leaves photos until the video is done**, if the video needs most of the memory.
- **It warns you before it starts** if the largest video probably won't fit even so. It still converts the video, but that may be very slow. For a 4K video on a computer with 8 GB, choose AV1. converto can't warn you about videos that are still in the cloud.

These figures come from a Mac with more memory. On a virtual Mac with only 8 GB, a simple 4K video took about 4 GB in either format. A detailed one hasn't been tried there and may need much more, so AV1 is still the safer choice.

### Stopping and running again

- **Ctrl+C** stops converto. **Ctrl+Z** pauses it, and typing `fg` carries on.
- **converto tries to keep a Mac awake while it converts files.** It still sleeps if you close the lid. Linux may go to sleep if it's set to.
- **Run the same command again to do the rest.** If you didn't keep the originals, converto passes over most converted photos, including [the lossless results of TIFFs and BMPs](#tiffs-and-bmps), but tries videos again. It converts a video a second time only if that halves its size, which loses a little more detail. It also tries files again if they didn't shrink enough last time.
- **If you kept the originals**, converto passes over the ones it has already converted, even if you've edited them since. The summary then lists those by name, because their results may be out of date. Don't delete an original that you've edited. To convert it again, or to try another format, move the earlier results somewhere else first.
- **If two originals have the same name**, such as `IMG_1.jpg` and `IMG_1.png`, their results are called `IMG_1.jpg.jxl` and `IMG_1.png.jxl` if you keep the originals. If you don't, they're called `IMG_1.jxl` and `IMG_1.png.jxl`. If you add one after the other was converted, converto goes by their dates to tell whose result `IMG_1.jxl` is. If it can't tell, it skips both and lists them in the summary, until you move that result somewhere else.

## More details

### Where it's been tested

Every change is tested on these systems:

- macOS 15, 26, and 27 on Apple silicon, with the tools from Homebrew
- Debian 13 on x86-64, with its own packages
- Ubuntu 26.04 on arm64, with its own packages

Before the first release, it was also tried on:

- About 900 sample photos and 200 sample videos from the web, from many phones, cameras, and programs
- Files that were only in iCloud Drive
- A shared folder on a network, including when the connection was lost partway

It hasn't been tried with:

- A real USB stick
- Cloud services other than iCloud Drive
- Slow-motion or HDR videos straight from an iPhone

Any other Linux system on arm64 or x86-64 should work if its tools are new enough, but hasn't been tested. On Fedora 44 (arm64) and Arch (x86-64), the commands above do install every tool that converto needs, but converto itself hasn't been run there.

### Tab completion

Pressing Tab can fill in converto's options as you type. If you used Homebrew, that's already installed, though you may need to [turn it on](https://docs.brew.sh/Shell-Completion).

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

In a script, nobody can answer questions, so `--images`, `--videos`, `--originals`, and `--mode` are required. With `--only`, leave out the option for the other kind. If some files are only in the cloud, `--cloud` is required too, unless they're all TIFFs or BMPs and you leave out `--tiffs-and-bmps`. Those stay in the cloud. A dry run doesn't need `--mode`. TIFFs and BMPs become JPEG XL lossless unless you add `--tiffs-and-bmps`, and files with the wrong extension keep their names unless you add `--misnamed rename`. For example:

```sh
converto ~/Pictures/Holiday --only images --images webp --originals keep --mode gentle
```

converto ends with one of these exit codes:

| Code | Meaning |
| --- | --- |
| 0 | It finished, and no file failed |
| 1 | Something other than the command needs fixing, such as a missing tool or a disconnected disk. Some files may already be converted |
| 2 | The command needs changing, and nothing was converted |
| 3 | It finished, but some files failed or couldn't be renamed because of an error |
| 130, 129, or 143 | It was stopped by Ctrl+C, a closed terminal, or a request to quit |

## Licence

[AGPL-3.0-or-later](LICENSE)
