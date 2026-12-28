# converto

A command-line tool that shrinks the images and videos in a folder by re-encoding them in more efficient formats, keeping a result only where it saves space.

## Language

**Run**:
One invocation of converto on a target, holding at most one image **Batch** and one video **Batch**.
_Avoid_: Session

**Batch**:
The **Originals** of one kind, images or videos, that a **Run** sets out to convert under the same choices. One that is **Skipped** later, such as for lack of disk space, stays in it.
_Avoid_: Job, queue, group

**Original**:
A file that a **Run** sets out to convert.
_Avoid_: Source, input

**Result**:
The converted file made from an **Original**, kept only if it passes every check and reaches the **Required saving**.
_Avoid_: Output, replacement

**Required saving**:
How much smaller than its **Original** a **Result** must be. It depends on the **Original**'s format, and is higher for some that are already efficient.
_Avoid_: Threshold, minimum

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
The **Outcome** of an **Original** that hit an error, or whose **Result** reached the **Required saving** but didn't pass a check, always with a reason.
_Avoid_: Broken

**Not reached**:
The **Outcome** of a file that a **Run** considered but left unfinished because of an **Interruption**, whatever error that caused.
_Avoid_: Cancelled

**Interruption**:
The early end of a **Run**, caused by the user, the system, a crash, or the loss of its target. A **Failed** **Original** doesn't interrupt a **Run**.
_Avoid_: Abort, cancellation

**Work folder**:
The hidden folder where a **Run** builds each **Result** before it goes into place.
_Avoid_: Temporary folder, cache
