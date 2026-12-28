// PROTOTYPE, throwaway. Made-up files and timings: nothing here reads or converts anything.

const rng = (seed) => () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

const MB = 1e6, GB = 1e9;

export const SCENARIOS = {
  everyday: {
    label: "Everyday folder", target: "~/Pictures/Lisbon", name: "Lisbon",
    images: 428, imageBytes: 2.6 * GB, videos: 12, videoBytes: 9.8 * GB, minutesPerGB: 6.5,
    skipped: [
      ["already efficient", 19, "azulejo-wall.webp"],
      ["would lose HDR", 9, "IMG_2207.heic"],
      ["part of a Live Photo", 6, "IMG_2231.heic"],
      ["unfamiliar extension", 2, "tram-notes.jpg_old"],
    ],
    notOpened: ["1 app library"],
  },
  thousands: {
    label: "Thousands of files", target: "~/Archive", name: "Archive",
    images: 12480, imageBytes: 41 * GB, videos: 86, videoBytes: 64 * GB, minutesPerGB: 6,
    cloud: [38, 1.9 * GB],
    skipped: [
      ["already efficient", 2114, "covers/harbour-poster.webp"],
      ["would lose HDR", 611, "2023/IMG_8841.heic"],
      ["part of a Live Photo", 402, "2023/IMG_8850.heic"],
      ["unsupported format", 57, "scans/deed-page-2.tiff"],
      ["motion photo", 31, "phone/PXL_4410.MP.jpg"],
      ["unfamiliar extension", 12, "misc/sunrise.jpg_old"],
    ],
    notOpened: ["3 app libraries", "7 Git repositories", "1 folder converto couldn't read"],
  },
  long: {
    label: "One very long video", target: "~/Movies/village-play-full-recording.mov", name: "village-play-full-recording", single: true,
    images: 0, imageBytes: 0, videos: 1, videoBytes: 148 * GB, minutesPerGB: 1.5, uhd: true,
    skipped: [], notOpened: [],
  },
  share: {
    label: "Awkward network share", target: "/Volumes/Attic/Scans", name: "Scans", noTrash: true,
    images: 4, imageBytes: 38 * MB, videos: 9, videoBytes: 14 * GB, minutesPerGB: 6, animations: 1,
    repaired: "tram-28.mov", freeBytes: 6.1 * GB, noAv1: true, noRoom: true,
    skipped: [["interlaced video", 3, "tape-04.mpg"], ["converted by an earlier run", 2, "tape-01.mkv"]],
    notOpened: [],
  },
  one: {
    label: "One photo", target: "~/Pictures/tram-in-the-rain.jpg", name: "tram-in-the-rain", single: true, larger: 1.03,
    images: 1, imageBytes: 4.2 * MB, videos: 0, videoBytes: 0, minutesPerGB: 1, skipped: [], notOpened: [],
  },
  nothing: {
    label: "Nothing to convert", target: "~/Pictures/Porto", name: "Porto", nothing: true,
    images: 0, imageBytes: 0, videos: 0, videoBytes: 0, minutesPerGB: 1,
    skipped: [["already efficient", 212], ["would lose HDR", 18]], notOpened: [],
  },
  missing: {
    label: "Missing tool", target: "~/Pictures/Lisbon", name: "Lisbon", missing: true,
    images: 428, imageBytes: 2.6 * GB, videos: 12, videoBytes: 9.8 * GB, minutesPerGB: 6.5, skipped: [], notOpened: [],
  },
};

const WORDS = ["harbour", "tram", "rooftops", "market", "ferry", "azulejo", "castle", "bridge", "sunset", "bakery", "garden", "stairs", "gulls", "lighthouse", "cafe", "courtyard"];
const VIDEO_WORDS = ["ferry-crossing", "sunset-timelapse", "street-music", "tram-ride", "market-walk", "waves", "fireworks", "castle-panorama", "dinner-toast", "rain-on-rooftops", "gulls-at-the-pier", "train-window"];
const FOLDERS = ["", "", "", "alfama/", "belem/", "day-trip-to-the-coast/"];

function names(random, kind, index) {
  const pick = (list) => list[Math.floor(random() * list.length)];
  if (kind === "video") return pick(FOLDERS) + VIDEO_WORDS[index % VIDEO_WORDS.length] + (index >= VIDEO_WORDS.length ? `-${Math.floor(index / VIDEO_WORDS.length) + 1}` : "") + pick([".mov", ".mp4", ".mp4"]);
  const roll = random();
  if (roll < 0.55) return `${pick(FOLDERS)}IMG_${1000 + index}.jpg`;
  if (roll < 0.75) return `${pick(FOLDERS)}Screenshot 2026-05-${String(1 + (index % 28)).padStart(2, "0")} at ${10 + (index % 12)}.${String(index % 60).padStart(2, "0")}.png`;
  return `${pick(FOLDERS)}${pick(WORDS)}-${pick(WORDS)}-${index}.${pick(["jpg", "png", "heic"])}`;
}

const IMAGE_RATIO = { jxl: 0.18, webp: 0.23, lossless: 0.72 };

function outcomeFor(ratio) {
  if (ratio <= 0.9) return ["converted"];
  if (Math.abs(ratio - 1) < 0.004) return ["dropped", "same size"];
  if (ratio > 1) return ["dropped", `${Math.max(1, Math.round((ratio - 1) * 100))}% larger`];
  return ["dropped", `only ${Math.max(1, Math.round((1 - ratio) * 100))}% smaller`];
}

export function makeRun(scenario, choices) {
  const random = rng(7);
  const weights = (n) => Array.from({ length: n }, () => Math.exp((random() + random() + random() - 1.5) * 2));
  const slow = choices.mode === "gentle" ? 3.4 : 1;

  const imageWeights = weights(scenario.images);
  const imageTotal = imageWeights.reduce((a, b) => a + b, 0);
  const images = imageWeights.map((weight, index) => {
    const size = (weight / imageTotal) * scenario.imageBytes;
    const spread = random(), chance = random();
    let ratio = IMAGE_RATIO[choices.image] * (0.6 + spread * 0.8);
    if (chance > 0.965) ratio = 0.91 + random() * 0.2;
    if (chance > 0.992) ratio = 1;
    if (scenario.larger) ratio = scenario.larger;
    let [outcome, note] = outcomeFor(ratio);
    if (index % 163 === 90) [outcome, note] = ["failed", index % 2 ? "the picture is cut short" : "couldn't be decoded"];
    return { kind: "image", name: scenario.single ? "tram-in-the-rain.jpg" : names(random, "image", index), size, result: size * ratio, outcome, note, took: slow * (0.4 + size / (4 * MB) * 0.35 + random() * 0.3) };
  });
  const workers = Array(7).fill(0);
  for (const image of images) {
    const next = workers.indexOf(Math.min(...workers));
    image.start = workers[next];
    image.end = workers[next] += image.took;
  }

  const videoWeights = weights(scenario.videos);
  const videoTotal = videoWeights.reduce((a, b) => a + b, 0);
  let clock = 0;
  const videos = videoWeights.map((weight, index) => {
    const size = (weight / videoTotal) * scenario.videoBytes;
    const length = (size / GB) * scenario.minutesPerGB * 60;
    let ratio = 0.24 + random() * 0.24;
    let outcome = "converted", note, stop = 1;
    if (scenario.videos > 1) {
      if (index % 12 === 3) [outcome, note, ratio, stop] = ["dropped", "gave up early, heading for 12% larger", 1.12, 0];
      if (index % 12 === 8) [outcome, note, ratio, stop] = ["dropped", "gave up at the size limit", 1.0, 0.86];
      if (index % 12 === 6) [outcome, note] = ["failed", "the original is damaged at 0:41"];
      if (scenario.noRoom && index === 4) [outcome, note, stop] = ["skipped", "no room on the disk", -1];
    }
    const speed = (choices.video === "av1" ? 0.55 : 2) * (scenario.uhd ? 4 : 1) * slow;
    const download = choices.cloud === "download" && index % 12 === 0 ? size / 6e6 : 0;
    const sample = stop < 0 ? 0 : 12 * slow * (scenario.uhd ? 4 : 1);
    const encode = length * speed * Math.max(0, stop);
    const check = outcome === "dropped" || stop < 0 ? 0 : length * 0.05 * slow;
    const video = { kind: "video", name: scenario.single ? "village-play-full-recording.mov" : names(random, "video", index), size, length, result: size * ratio, outcome, note, start: clock, download, sample, encode, check };
    Object.assign(video, { lostTrack: outcome === "converted" && index % 4 === 0, becameMkv: outcome === "converted" && index % 6 === 5 });
    clock += download + sample + encode + check + 0.1;
    video.end = clock;
    return video;
  });

  const imagesEnd = Math.max(0, ...images.map((file) => file.end));
  return { images, videos, imagesEnd, videosEnd: clock, total: Math.max(imagesEnd, clock) };
}

// Images finish long before videos, so playback spends half its time on each part.
export function clockAt(run, progress) {
  if (progress >= 1) return run.total;
  const first = Math.min(run.imagesEnd, run.videosEnd) || run.total;
  if (first === run.total) return run.total * progress;
  return progress < 0.5 ? first * progress * 2 : first + (run.total - first) * (progress - 0.5) * 2;
}

export function batchAt(files, time) {
  const batch = { total: files.length, bytes: 0, done: 0, doneBytes: 0, left: 0, waiting: 0, saved: 0, freedBytes: 0, convertedBytes: 0, active: [], finished: [], unreached: [], counts: { converted: 0, dropped: 0, failed: 0, skipped: 0 } };
  let end = 0;
  for (const file of files) {
    batch.bytes += file.size;
    end = Math.max(end, file.end);
    if (file.end <= time) {
      batch.done++;
      batch.doneBytes += file.size;
      batch.counts[file.outcome]++;
      batch.finished.push(file);
      const now = file.outcome === "converted" ? file.result : file.size;
      batch.left += now;
      batch.saved += file.size - now;
      if (file.outcome === "converted") { batch.convertedBytes += file.result; batch.freedBytes += file.size; }
      continue;
    }
    batch.unreached.push(file);
    batch.waiting += file.size;
    if (file.start <= time) batch.active.push({ file, ...phaseAt(file, time - file.start) });
  }
  batch.finished.sort((a, b) => a.end - b.end);
  batch.eta = Math.max(0, end - time);
  batch.over = batch.done === batch.total;
  return batch;
}

function phaseAt(file, elapsed) {
  if (file.kind === "image") return { phase: "converting", part: elapsed / file.took };
  if (elapsed < file.download) return { phase: "downloading", part: 0 };
  elapsed -= file.download;
  if (elapsed < file.sample) return { phase: "trying short samples", part: 0 };
  if (elapsed < file.sample + file.encode) return { phase: "converting", part: (elapsed - file.sample) / (file.encode || 1) };
  return { phase: "checking", part: 1 };
}

export function estimates(scenario) {
  const result = {};
  for (const format of Object.keys(IMAGE_RATIO)) {
    const run = makeRun({ ...scenario, videos: 0 }, { image: format, mode: "fast" });
    const saving = batchAt(run.images, Infinity).saved / scenario.imageBytes;
    const low = Math.round((saving * 100 - 5) / 5) * 5;
    result[format] = { low, high: low + 10, from: scenario.imageBytes * (1 - (low + 10) / 100), to: scenario.imageBytes * (1 - low / 100) };
  }
  return result;
}
