# converto

A command-line tool that shrinks the images and videos in a folder by re-encoding them in more efficient formats, keeping a result only where it saves space.

## Language

**Run**:
One invocation of converto on a target, holding at most one image **Batch** and one video **Batch**.
_Avoid_: Session

**Batch**:
All the files of one kind, images or videos, that a **Run** converts under the same choices.
_Avoid_: Job, queue, group

**Original**:
A file that a **Run** sets out to convert.
_Avoid_: Source, input

**Result**:
The converted file made from an **Original**, kept only if it passes every check and saves space.
_Avoid_: Output, replacement

**Replace**:
To put a **Result** in its **Original**'s place and move the **Original** to the Trash, or delete it where there is no Trash. When originals are kept, nothing is replaced.
_Avoid_: Overwrite, swap

**Interruption**:
The early end of a **Run**, caused by the user, the system, a crash, or the loss of its target. An **Original** that fails to convert doesn't interrupt a **Run**.
_Avoid_: Abort, cancellation

**Work folder**:
The hidden folder where a **Run** builds each **Result** before it goes into place.
_Avoid_: Temporary folder, cache
