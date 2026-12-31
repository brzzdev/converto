# converto

A command-line tool that shrinks the images and videos in a folder by re-encoding them in more efficient formats, keeping a result only where it saves space.

## Language

**Target**:
The one folder or file that a **Run** is pointed at. A folder includes its subfolders. A **Run** refuses one in the Trash.
_Avoid_: Path, directory

**Closed folder**:
A folder whose files belong to an app, a disc, or a camcorder, such as a Photos library. A **Run** never enters one, and refuses it as a **Target**.
_Avoid_: Package, bundle, app library

**Run**:
One invocation of converto on a **Target**, holding at most one image **Batch** and one video **Batch**.
_Avoid_: Session

**Dry run**:
A preview of what a **Run** would do with each file it considers, without changing anything.
_Avoid_: Simulation, test run

**Mode**:
How a **Run** shares the computer with other work, either **Fast** or **Gentle**. It affects how long the **Run** takes, never which **Results** are kept or how good they look.
_Avoid_: Speed, profile, priority

**Fast**:
The **Mode** that favours finishing a **Run** quickly, even if other heavy work slows down.
_Avoid_: Normal, full speed

**Gentle**:
The **Mode** that gives way to other work, so a **Run** takes longer.
_Avoid_: Background, slow, low priority

**Batch**:
The **Originals** of one kind, images or videos, that a **Run** sets out to convert. One that is **Skipped** later, such as for lack of disk space, stays in it. So does one that **Failed** because it couldn't be read.
_Avoid_: Job, queue

**Image group**:
The part of an image **Batch** that gets one format: either its TIFFs, BMPs, and **Marked results**, or all its other images.
_Avoid_: Kind, category

**Original**:
A file that a **Run** sets out to convert.
_Avoid_: Source, input

**Result**:
The converted file made from an **Original**, kept only if it passes every check and reaches the **Required saving**.
_Avoid_: Output, replacement

**Marked result**:
A lossless JPEG XL that a **Run** made from a TIFF or BMP, with a small mark inside that says so. It may be the only full copy, so it stays lossless unless the user chooses a lossy format for TIFFs and BMPs.
_Avoid_: Tagged file, protected file

**Required saving**:
How much smaller than its **Original** a **Result** must be. It's higher for some **Original** formats that are already efficient.
_Avoid_: Threshold, minimum

**Estimate**:
How much an image format would save on an **Image group**, worked out from part of its **Originals** before any is converted, and given as a range. There's none if the range is too wide to be useful.
_Avoid_: Prediction, forecast

**Replace**:
To put a **Result** in its **Original**'s place and move the **Original** to the Trash, or delete it where there is no Trash. When originals are kept, nothing is replaced.
_Avoid_: Overwrite, swap

**Outcome**:
The one way each file that a **Run** considers ends up: **Converted**, **Skipped**, **Dropped**, **Failed**, or **Not reached**.
_Avoid_: Status, state

**Converted**:
The **Outcome** of an **Original** whose **Result** was kept.
_Avoid_: Done, succeeded

**Skipped**:
The **Outcome** of a file that a **Run** considered but chose not to encode, always with a reason.
_Avoid_: Ignored

**Dropped**:
The **Outcome** of an **Original** that was tried but couldn't reach the **Required saving**, including one given up on early.
_Avoid_: Rejected

**Failed**:
The **Outcome** of a file that hit an error, or whose **Result** reached the **Required saving** but didn't pass a check, always with a reason.
_Avoid_: Broken

**Not reached**:
The **Outcome** of a file that a **Run** considered but an **Interruption** left unfinished, even if it also hit an error.
_Avoid_: Cancelled

**Interruption**:
The early end of a **Run**, caused by the user, the system, a crash, or the loss of its **Target** or the folder its **Results** go to. A **Failed** **Original** doesn't interrupt a **Run**.
_Avoid_: Abort, cancellation

**Misnamed**:
Having an extension that's common for images or videos, but wrong for what the file really is. A **Run** can rename such a file if it isn't **Converted**, but only if the user agreed to that.
_Avoid_: Mislabelled, wrong type

**Work folder**:
The hidden folder where a **Run** builds each **Result** before it goes into place, and where an **Original** waits to be deleted until its **Result** is there.
_Avoid_: Temporary folder, cache

**Repair**:
To finish or undo a **Replace** that a crash cut short, so that either the **Original** or its **Result** is in its place. The next **Run** that uses the **Work folder** does it before anything else, unless it needs a **Cloud-only** file, which the user has to download first. A **Run** on a subfolder does it for whatever belongs there.
_Avoid_: Recover, resume, clean up

**Cloud-only**:
Listed on this Mac, but with contents that are only in iCloud Drive or a similar service. Opening such a file downloads it, so a **Run** opens one only if the user agreed to that.
_Avoid_: Offline, evicted, placeholder

**Motion photo**:
A single photo file with a short video hidden after the picture, as some Android phones save. A **Live Photo** is two files instead.

**Live Photo**:
Apple's pairing of a photo file with a separate short video file, joined by an identifier in both.
