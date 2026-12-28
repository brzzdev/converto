# converto

A command-line tool that shrinks the images and videos in a folder by re-encoding them in more efficient formats, keeping a result only where it saves space.

## Language

**Run**:
One invocation of converto on a target, holding at most one image **Batch** and one video **Batch**.
_Avoid_: Session

**Batch**:
All the **Originals** of one kind, images or videos, that a **Run** converts under the same choices. Files **Skipped** before converting starts aren't in it.
_Avoid_: Job, queue, group

**Original**:
A file that a **Run** sets out to convert.
_Avoid_: Source, input

**Result**:
The converted file made from an **Original**, kept only if it passes every check and reaches the **Required saving**.
_Avoid_: Output, replacement

**Required saving**:
How much smaller than its **Original** a **Result** must be to be kept. It's higher for an **Original** that is already in an efficient format.
_Avoid_: Threshold, minimum

**Replace**:
To put a **Result** in its **Original**'s place and move the **Original** to the Trash, or delete it where there is no Trash. When originals are kept, nothing is replaced.
_Avoid_: Overwrite, swap

**Outcome**:
How a file ends a **Run**: **Converted**, **Skipped**, **Dropped**, **Failed**, or **Not reached**. Each file has exactly one.
_Avoid_: Status, state

**Converted**:
The **Outcome** of an **Original** whose **Result** was kept.
_Avoid_: Done, succeeded

**Skipped**:
The **Outcome** of a file that a **Run** never tried to encode, always with a reason.
_Avoid_: Ignored, dropped

**Dropped**:
The **Outcome** of an **Original** that was tried but couldn't reach the **Required saving**, including one given up on early.
_Avoid_: Skipped, rejected

**Failed**:
The **Outcome** of an **Original** that hit an error, or whose **Result** didn't pass a check.
_Avoid_: Dropped, broken

**Not reached**:
The **Outcome** of an **Original** left unfinished by an **Interruption**.
_Avoid_: Skipped, cancelled

**Interruption**:
The early end of a **Run**, caused by the user, the system, a crash, or the loss of its target. An **Original** that fails to convert doesn't interrupt a **Run**.
_Avoid_: Abort, cancellation

**Work folder**:
The hidden folder where a **Run** builds each **Result** before it goes into place.
_Avoid_: Temporary folder, cache
