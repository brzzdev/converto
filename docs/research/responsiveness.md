# Keeping a computer responsive during a long conversion

## Short answer

- **Fast mode:** no scheduling policy and the encoders' own thread counts. Run images four at a time with four threads each on a 14-core Mac, then videos one at a time.
- **Gentle mode on macOS:** run each encoder under the utility QoS clamp (`taskpolicy -c utility`, or `posix_spawnattr_set_qos_class_np`). Other work ran as fast as it did with no encode, within the noise. Encodes took about 3.6 times as long on this busy Mac, and about twice as long in its quietest moments.
- **Don't use background priority as gentle mode.** It confines the encoder to the efficiency cores and made encodes 8 to 16 times slower, with no measurable gain in responsiveness over utility. Its merits are energy (about a sixth of the unrestricted figure) and the fact that it can be switched on and off during an encode.
- **`nice` does nothing useful on macOS.** At its maximum of 20 it was indistinguishable from no policy.
- **Capping threads at four** is a good middle setting: 1.3 to 2.1 times slower, with smooth interactive work, though a parallel job beside it still ran about 20 to 30% slower.
- **Images before or beside a video:** no measurable difference in total time. Run them in turn, because that is simpler and uses the same resources.
- **Linux gentle mode:** `SCHED_IDLE` (or `nice` 19) plus the idle I/O class. This comes from documentation and wasn't measured.
- **Staying awake:** hold `PreventUserIdleSystemSleep` for the run. `caffeinate -i -w <own pid>` does it with no dependency or unsafe code, and ends even if the parent is killed.

## How this was measured

An M4 Max (10 performance and 4 efficiency cores) on mains power, macOS 27.3.1, with FFmpeg 9.1, x265 4.4, SVT-AV1 4.3.0, and cjxl 0.13.0. The final data set is 380 trials with no failed encodes.

| Workload | Settings |
| --- | --- |
| x265 | `libx265`, preset medium, CRF 22 |
| SVT-AV1 | `libsvtav1`, preset 6, CRF 32 |
| VideoToolbox | `hevc_videotoolbox`, `-q:v 60` |
| cjxl | distance 1, effort 7, pixels re-encoded, 14 images, one thread each, 14 at a time (4 at a time when capped) |

The video is the first 125 frames of a 1080p 25 fps H.264 clip, decoded in software by the same FFmpeg process. "Capped" means `pools=4` for x265 and `lp=2` for SVT-AV1, both with two decoder threads. SVT-AV1's `lp` is a level from 0 to 6 and [does not state a thread count](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.3.0/Docs/Parameters.md); level 2 averaged about 3.4 cores here.

A purpose-written C harness started the encodes and ran two kinds of foreground work:

- **Interactive probe:** a fixed CPU task (about 9 ms here) due every 30 ms, on one user-interactive thread and one default-QoS thread. Its latency runs from when it was due to when it finished.
- **Parallel probe:** a fixed job on 14 default-QoS threads, standing in for a compile. The figure is its elapsed time, starting about a second into an encode.

Conditions were shuffled within each round, with five to nine trials per condition (four for "utility and capped"). Other processes used 0.6 to 12.6 cores (median 3.4) and the load average ranged from 7 to 78 (median 17), so **elapsed times are noisy**. The tables show medians with the full range. A difference counts as real below when a two-sided Mann-Whitney test gives p < 0.05. Many comparisons were made without correction, so treat values near that line as weak.

**Core placement was measured, not inferred.** `proc_pid_rusage` with `RUSAGE_INFO_V6` reports a process's CPU time and energy, and separately the part on performance cores (`ri_user_ptime`, `ri_system_ptime`, and `ri_penergy_nj`), without root. The fields are in the macOS SDK's `sys/resource.h`. Energy covers the encoder process only and is the kernel's own estimate.

## What each policy costs

Time, CPU, and energy are per encode, or per set of 14 images for cjxl. "Slowdown" compares median elapsed time with no policy.

### x265

| Policy | Elapsed (s) | Slowdown | CPU (s) | On performance cores | Energy (J) |
| --- | --- | --- | --- | --- | --- |
| None | 1.09 (0.95–1.29) | 1.0 | 9.6 | 80% | 45 |
| `nice -n 20` | 1.04 (0.95–1.62) | 1.0 | 9.3 | 82% | 46 |
| Capped | 1.79 (1.75–1.89) | 1.6 | 7.5 | 100% | 46 |
| `-c utility` | 4.06 (2.07–6.19) | 3.7 | 15.2 | 43% | 30 |
| Utility and capped | 4.41 (2.89–4.62) | 4.0 | 13.0 | 57% | 29 |
| `-c background` | 17.6 (12.2–44.2) | 16 | 30.0 | 0% | 8 |
| `-b` | 16.2 (11.2–19.6) | 15 | 31.0 | 0% | 7 |

### SVT-AV1

| Policy | Elapsed (s) | Slowdown | CPU (s) | On performance cores | Energy (J) |
| --- | --- | --- | --- | --- | --- |
| None | 1.25 (1.11–1.35) | 1.0 | 10.0 | 82% | 48 |
| `nice -n 20` | 1.26 (1.14–1.75) | 1.0 | 10.1 | 80% | 48 |
| Capped | 2.62 (2.60–2.76) | 2.1 | 8.9 | 95% | 51 |
| `-c utility` | 4.50 (1.67–6.34) | 3.6 | 15.4 | 48% | 33 |
| Utility and capped | 4.79 (4.34–5.44) | 3.8 | 14.3 | 58% | 33 |
| `-c background` | 19.9 (14.4–109) | 16 | 31.8 | 0% | 8 |
| `-b` | 16.9 (12.1–22.0) | 14 | 31.9 | 0% | 8 |

### cjxl

| Policy | Elapsed (s) | Slowdown | CPU (s) | On performance cores | Energy (J) |
| --- | --- | --- | --- | --- | --- |
| None | 8.15 (7.97–8.33) | 1.0 | 39.2 | 86% | 229 |
| `nice -n 20` | 8.04 (7.79–8.31) | 1.0 | 39.5 | 84% | 226 |
| Capped (4 at a time) | 10.3 (10.2–10.7) | 1.3 | 35.6 | 100% | 250 |
| `-c utility` | 29.1 (15.9–48.0) | 3.6 | 72.0 | 41% | 127 |
| `-c background` | 86.9 (64.7–397) | 11 | 132 | 0% | 39 |
| `-b` | 69.0 (66.3–90.4) | 8.5 | 134 | 0% | 37 |

### VideoToolbox (hardware)

| Policy | Elapsed (s) | Slowdown | CPU (s) | On performance cores | Energy (J) |
| --- | --- | --- | --- | --- | --- |
| None | 0.51 (0.49–0.51) | 1.0 | 1.3 | 95% | 6 |
| `-c utility` | 0.51 (0.50–0.58) | 1.0 | 1.3 | 94% | 6 |
| `-c background` | 1.79 (1.64–4.47) | 3.5 | 3.5 | 0% | 1 |
| `-b` | 2.93 (1.66–4.43) | 5.8 | 3.3 | 0% | 1 |

The CPU and energy columns exclude work done outside the FFmpeg process, including the media engine itself.

Two things follow from these tables:

- **Utility gives way under load.** It isn't confined to efficiency cores. When the Mac was quietest (about one other core busy), an x265 encode under utility took 2.1 s with 69% of its CPU time on performance cores. With six other cores busy it took 6.2 s with 32%. That matches Apple's description of utility as [a balance between responsiveness, performance, and energy efficiency](https://developer.apple.com/documentation/apple-silicon/tuning-your-code-s-performance-for-apple-silicon).
- **Background can starve.** With 11 to 13 other cores busy, background encodes ran up to 109 s for a 5 s clip, and the 14 images took nearly 7 minutes.

## What each policy does to other work

With no encode, the parallel probe took 0.80 s (0.71–2.47) and the interactive probe's 95th percentile was 10.2 ms (9.1–13.6), over 15 trials each.

| Policy | Parallel probe beside x265 (s) | Beside SVT-AV1 (s) | Beside cjxl (s) | Interactive p95 beside x265 (ms) | Beside SVT-AV1 (ms) | Beside cjxl (ms) |
| --- | --- | --- | --- | --- | --- | --- |
| No encode | 0.80 | 0.80 | 0.80 | 10.2 | 10.2 | 10.2 |
| None | 1.36 | 1.43 | 1.50 | 11.7 | 12.1 | 11.4 |
| `nice -n 20` | 1.45 | 1.26 | 1.50 | 11.6 | 13.2 | 11.9 |
| Capped | 1.00 | 0.96 | 1.03 | 9.2 | 9.3 | 9.2 |
| `-c utility` | 0.76 | 0.77 | 0.80 | 9.9 | 10.1 | 11.3 |
| Utility and capped | 0.80 | 0.74 | not run | 9.9 | 10.5 | not run |
| `-c background` | 0.85 | 0.86 | 0.77 | 12.1 | 10.4 | 12.0 |
| `-b` | 0.85 | 0.75 | 0.76 | 11.8 | 10.6 | 11.5 |

**Bigger than the noise:**

- An unrestricted encode made the parallel probe 70 to 90% slower than no encode, for all three encoders (p ≤ 0.005).
- `nice` gave the same slowdown (p ≤ 0.005 against no encode, p ≥ 0.59 against no policy).
- Capping cut that to about 20 to 30%, better than no policy (p ≤ 0.012) but still worse than no encode (p ≤ 0.016).
- Under utility and both background settings, the parallel probe beat no policy for all three encoders (p ≤ 0.012) and couldn't be told apart from no encode (p ≥ 0.29).
- Beside SVT-AV1, no policy raised the interactive 95th percentile above no encode (p = 0.003). Capping lowered it against no policy for all three encoders (p ≤ 0.012), and utility did so for the two video encoders (p = 0.042 for x265, which is weak, and 0.005 for SVT-AV1).

**Not bigger than the noise:**

- `-c background` against `-b`, on elapsed time and on every probe (p ≥ 0.14).
- Any responsiveness gain from background over utility (p ≥ 0.11 for the software encoders). For VideoToolbox, background had slightly worse interactive latency than utility (p ≤ 0.037).
- Clamping and capping together against clamping alone (p ≥ 0.31).
- Worst-case interactive latency. Single spikes above 50 ms happened in several conditions, including with no encode at all.

Capping and utility trade places. Capping had the lower interactive 95th percentile beside x265 and cjxl (p = 0.022 each, by 1 to 2 ms), and utility left more for the parallel probe beside SVT-AV1 and cjxl (p = 0.001 and 0.037).

The table shows the user-interactive probe thread. The default-QoS thread followed the same pattern.

**The interactive effect is small.** Even an unrestricted encode added only 1 to 2 ms to a 9 ms task at the 95th percentile. The scheduler already favours interactive work: its [design notes](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/doc/scheduler/sched_clutch_edge.md) aim for low-latency CPU access for high-QoS threads. What an owner would notice is other heavy work slowing down.

These probes cover CPU only. Heat, fan noise, memory pressure, GPU use, and disk contention weren't measured. Background state also [throttles disk and network I/O](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/man/man2/getpriority.2), which could matter for large files on slow disks.

## The hardware encoder

VideoToolbox leaves the CPU mostly free. It used 1.3 s of CPU against x265's 9.6 s, and most of that is probably the software H.264 decode, though the split wasn't measured. The interactive probe showed no effect. The parallel probe still slowed to 1.10 s (0.94–5.15, p = 0.007 against no encode). Adding the utility clamp cost no time and brought it back to 0.76 s.

At these settings its output was 1.35 MB against x265's 0.84 MB, 61% larger. **Those files aren't matched for quality**, so this isn't the size cost of the hardware encoder. The codec research should supply that.

## Dividing image work

24 images totalling 226 megapixels, with no policy and five trials each:

| Images at once × threads each | Elapsed (s) | CPU (s) | Interactive p95 (ms) |
| --- | --- | --- | --- |
| 14 × 1 (`--num_threads=0`) | 11.9 (10.7–12.5) | 87 | 11.9 |
| 10 × 1 (`--num_threads=0`) | 12.6 (12.6–12.9) | 83 | 11.1 |
| 7 × 2 | 10.3 (9.6–11.4) | 89 | 12.7 |
| 4 × 4 | 9.8 (9.0–10.6) | 90 | 12.9 |
| 2 × 7 | 10.3 (9.7–10.8) | 88 | 13.0 |
| 1 × 14 | 13.8 (13.4–14.0) | 93 | 15.5 |

Both extremes were slower than 4 × 4 (p = 0.012). The three middle settings can't be separated. One image in this set took about 8 s on a single thread, which sets a floor for the single-threaded rows, so a larger batch with fewer outliers would narrow the gap. A few threads per image protects against that long tail, and holds fewer decoded images in memory than 14 at once. Memory wasn't measured.

### Images beside a video

The 14-image set plus two video encodes, with no policy and five trials each:

| Order | With x265 (s) | With SVT-AV1 (s) |
| --- | --- | --- |
| Images, then video | 10.3 (9.8–13.0) | 10.9 (10.5–11.8) |
| Together, 14 images at once | 10.0 (9.7–10.6) | 10.3 (9.4–12.1) |
| Together, 4 images at once | 10.9 (10.2–11.3) | 11.3 (10.6–11.9) |

In turn against together (14 at once) differed by 3% for x265 (p = 0.53) and 6% for SVT-AV1 (p = 0.14), which is inside the noise. Under the background clamp with x265, running in turn had the lower median (72 s against 81 s), but with three trials that isn't established either (p = 0.08). Both encoders already fill the machine, so overlapping them moves work around without adding capacity.

Hardware video encoding could be different, because it leaves the CPU free for images. That combination wasn't tested.

## Inheritance, and changing a running encode

Each case was tested with a CPU-bound process, reading its live performance-core share before and after. The x265 switch was also tested on a real encode.

| Policy | Inherited by children | Can be applied to a running process | Can be lifted from a running process |
| --- | --- | --- | --- |
| `taskpolicy -c utility` or `-c background` | Yes | No | No |
| `taskpolicy -b`, set at launch | Yes | n/a | No |
| `taskpolicy -b -p <pid>`, set from outside | Yes, by children started afterwards | Yes | Yes, with `-B -p <pid>` |
| `nice` and `renice` | Yes | Yes, to a lower priority | No (`Permission denied`) |

- **A running encode can be switched both ways.** x265 went from 9.2 cores (83% performance) to 1.7 cores (0%) with `-b -p`, then back to 9.3 cores (75%) with `-B -p`.
- **`-B -p` can't undo a launch-time `-b`,** though it exits 0. The kernel keeps [separate flags](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/bsd/kern/kern_resource.c#L1216-L1264) for background state a process set on itself and state set from outside, and `-B -p` clears only the outside one. `taskpolicy -b` sets the first kind before it replaces itself with the program.
- **`-c` with `-p` is silently ignored.** It exits 0 and changes nothing. In the [source](https://github.com/apple-oss-distributions/system_cmds/blob/system_cmds-1042.120.1/taskpolicy/taskpolicy.c), `-p` returns before the clamp is applied.
- **Switching affects one process, not a tree.** Children already running keep their state. A child started while its parent was in the background stayed there after the parent was lifted, until it was lifted by its own pid.
- **The clamp and the switch combine.** A process started with `-c utility` went to efficiency cores with `-b -p` and returned with `-B -p`.
- **`SIGSTOP` and `SIGCONT` pause and resume** an encode, with CPU use dropping to zero.

Inheritance also follows from [`task_policy_create`](https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.121.6/osfmk/kern/task_policy.c#L734-L747), which copies the clamp and both background flags from the parent. That published source is older than the macOS version tested, but the behaviour matched.

## Setting this from Rust

Routes 2 to 4 were built and run in a small Rust prototype. Route 1 was run only from the shell and a C test harness, not from Rust.

1. **Wrap the command:** `Command::new("/usr/sbin/taskpolicy").args(["-c", "utility", "ffmpeg", …])`. No unsafe code. `taskpolicy` replaces itself with the program, so the child's pid, exit status, and signals are the encoder's own.
2. **Call `posix_spawnattr_set_qos_class_np` directly.** This is the public API for the clamp, in the SDK's `pthread/spawn.h` since macOS 10.10, accepting only utility and background. `std::process::Command` has no hook for spawn attributes and the `libc` crate doesn't declare the function, so it means a private `extern "C"` declaration and rebuilding pipes, arguments, and environment around `posix_spawnp`.
3. **`setpriority(PRIO_DARWIN_PROCESS, child.id(), PRIO_DARWIN_BG)` from the parent after spawning,** and the same call with 0 to undo it. `libc` has the function and constants. This is the only route that can be switched during an encode. The man page says only pid 0 is supported, but the kernel accepts another process of the same user, and `taskpolicy -p` relies on that.
4. **The same call inside [`CommandExt::pre_exec`](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html#tymethod.pre_exec).** It works, but it's an unsafe hook and sets the kind of background state the parent can't lift. Route 3 is better.

Route 1 suits gentle mode, with route 3 on top if a deeper, switchable setting is wanted. If converto links encoders as libraries instead of running them, there is no child to clamp: it would need to start itself again under the clamp, set QoS on each thread it creates, or put its whole process in the background. None of those was tested with an encoder's internal threads.

## Linux equivalents

These come from documentation and weren't measured.

| Need | Linux mechanism | Notes |
| --- | --- | --- |
| Lowest CPU priority | `chrt --idle 0 <command>`, or `sched_setscheduler` with `SCHED_IDLE` | [Lower than nice 19, and ignores the nice value](https://man7.org/linux/man-pages/man7/sched.7.html) |
| Lower CPU priority | `nice -n 19` | Within one terminal session it competes as expected, but [autogrouping](https://man7.org/linux/man-pages/man7/sched.7.html) shares the CPU between sessions, so it may do little against other windows |
| Lowest disk priority | `ionice -c 3` | [Gets the disk only when nothing else needs it](https://man7.org/linux/man-pages/man2/ioprio_set.2.html), and needs no privileges since Linux 2.6.25 |
| Limit a whole process tree | `systemd-run --user --scope -p CPUWeight=idle` | [Runs only when no sibling group wants the CPU](https://github.com/systemd/systemd/blob/main/man/systemd.resource-control.xml). Needs systemd. Whether user sessions may use the CPU controller by default wasn't checked |

- **Inheritance:** children inherit the [scheduling policy](https://man7.org/linux/man-pages/man7/sched.7.html), the [nice value](https://man7.org/linux/man-pages/man2/setpriority.2.html), and the [I/O priority](https://docs.kernel.org/block/ioprio.html).
- **Changing a running encode:** scheduling policy, nice value, and I/O priority are [per thread](https://man7.org/linux/man-pages/man2/sched_setscheduler.2.html) on Linux, so a change must visit every thread (`chrt --all-tasks --pid`). Lowering needs no privileges. Raising again is limited by `RLIMIT_NICE`, though a process may leave `SCHED_IDLE` if its nice value is within that limit.
- **From Rust:** set these in `pre_exec`, or wrap the command with `chrt` and `ionice`. Setting them before the encoder starts avoids having to visit its threads.
- **Core types:** there's no portable equivalent of "efficiency cores only". The scheduler decides, or `taskset` pins to core numbers that differ between machines.

`nice` failing on macOS says nothing about Linux, where the nice value is a real weight in the scheduler.

## Keeping the machine awake

macOS offers `PreventUserIdleSystemSleep`. The SDK's `IOPMLib.h` says the display may still sleep, and that the system can still sleep for a closed lid, the Apple menu, or a low battery. So a long run on a closed laptop will pause whichever method is used.

| | `caffeinate -i -w <own pid>` | IOKit `IOPMAssertionCreateWithName` |
| --- | --- | --- |
| Assertion held | Same type | Same type |
| Code | Spawn one child | About 30 lines of unsafe FFI, or a crate such as [`keepawake`](https://github.com/segevfiner/keepawake-rs/) or `objc2-io-kit` |
| If converto is killed | `caffeinate` exits when the watched pid goes | macOS drops the assertion |
| Shown in `pmset -g assertions` | As `caffeinate` | Under the program's own name and reason |

Both were tested, including with `SIGKILL`. **Recommendation:** start with `caffeinate -i -w`. It should be a side process rather than a wrapper, so pids and signals stay simple. A private assertion is worth the extra code only if showing converto's own name matters.

On Linux, [`systemd-inhibit`](https://github.com/systemd/systemd/blob/main/man/systemd-inhibit.xml) `--what=idle:sleep` wraps a command, and logind's [`Inhibit()`](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html) D-Bus call does the same from code. Systems without systemd have neither, so a failure here should be a warning.

## Recommendation

| | Fast | Gentle |
| --- | --- | --- |
| macOS policy | None | Utility clamp on every encoder process |
| Linux policy | None | `SCHED_IDLE` and the idle I/O class |
| Encoder threads | Encoder default | Encoder default |
| Images | About a quarter of the core count at once, four threads each | Same |
| Videos | One at a time, after the images | Same |
| Sleep | Prevented for the run | Prevented for the run |

Capping threads as well as clamping added nothing measurable, so gentle mode needs one mechanism, not two. The four-image layout wasn't measured under the clamp.

If a third setting is ever wanted for scheduled overnight work, use route 3 above. It uses the least energy and can be switched during an encode, but it's too slow to be the ordinary gentle mode.

If gentle mode at 3.6 times the time turns out to be too slow in practice, capping threads is the fallback. It costs 1.3 to 2.1 times, and interactive work stays smooth, but builds and other parallel jobs lose about a quarter of their speed.

## Not established

- Results on other Macs. A base model with fewer performance cores could behave differently, and one machine can't show it.
- Long runs. Clips were 5 s, so heat and sustained clock speeds aren't covered.
- 4K video, slower presets, WebP encoding, and larger image batches.
- Whether the slowdown ratios hold on an idle Mac. This one always had other work running, which penalises utility and background most.
- Any Linux behaviour in practice.
- The hardware encoder's size cost at matched quality.
