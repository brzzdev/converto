# Can Claude or Codex name files from their contents?

Researched on 28 December 2026 for [ticket 7](https://github.com/brzzdev/converto/issues/7).

## Short answer

Leave content naming out of v1.

- **Cheap: yes.** The cheapest models cost well under a tenth of a US cent per image when several go in one request.
- **Easy: only partly.** Both CLIs work without interaction, but each needs its own install, sign-in, flags, and output parser. The official Anthropic Rust SDK is async, and OpenAI has no official Rust SDK.
- **Reliable: no.** Most names were sensible, but the same picture often got a different name on the next run. Neither cloud route reads JPEG XL, which is one of converto's two image outputs. Given a JPEG XL file, Claude Code returned an empty list with a success status. Codex ran shell commands for 34 seconds and then returned a wrong name.
- **Private: no.** The cloud routes send the pictures to Anthropic or OpenAI, where they can be kept for 30 days or, on some personal plans, much longer.

If naming is wanted later, start with Apple's on-device model on macOS 27. It named an image in about 0.7 seconds, needed no account, sent nothing to a cloud model, and opened JPEG XL, HEIC, and WebP directly. Its names were plainer and sometimes missed the point, so it would still need a preview and a way to undo.

## What was tested

Eight still images and one 18-second video, all from Wikimedia Commons and listed under [Samples](#samples). Each still was reduced to at most 1,024 pixels on its long edge, stripped of metadata, and given a neutral filename, so a model could not copy the answer. The video became one 2 × 2 sheet of frames.

- Claude Code 2.1.358 with `claude-haiku-5-5` at low effort: 10 calls.
- Codex CLI 0.180.0 with `gpt-6-luna` at low effort: 10 calls, one of which failed before reaching a model.
- Apple's Vision and Foundation Models frameworks on an M4 Max running macOS 27.3.1, through a small Swift program. The system reported the model as "AFM 3 Core Advanced" with an 8,192-token context.

Every request asked for three to six lowercase words joined by hyphens, returned through a JSON schema. This is a small sample: it shows what can go wrong, not how often. Elapsed times are noisy, because the machine was busy (load average 18 to 43) and the cloud calls also depend on the network.

## The options compared

"Measured" columns come from the runs above. API figures are estimates from published prices, because no direct API calls were made.

| Route | Setup | Time, one image | Time, nine images in one call | Cost per image |
| --- | --- | --- | --- | --- |
| `claude -p`, Haiku 5.5 | Claude Code and a sign-in | 1.5 to 2.6 s measured | 2.7 and 2.9 s measured | $0.0002 to $0.0008 singly, $0.0003 in a batch of nine (reported by the CLI at list price) |
| `codex exec`, GPT-6 Luna | Codex and a sign-in | 1.8 to 3.1 s measured | 2.6 and 3.1 s measured | about $0.0019 singly, $0.0003 in a batch of nine (reported tokens × API list price) |
| Anthropic API, Haiku 5.5 | API key and billing | not measured | not measured | about $0.00015, or half that through the Batch API |
| Apple on-device model | macOS 27 and an eligible Mac | 0.6 to 1.0 s measured, first call 1.3 to 1.9 s | not tested | none |

The API estimate assumes a 1,024 × 683 image (925 visual tokens), about 200 tokens of prompt and schema, and 80 tokens of output. The sources are Anthropic's [image token rule](https://platform.claude.com/docs/en/build-with-claude/vision) and [prices](https://platform.claude.com/docs/en/about-claude/pricing): $0.10 per million input tokens and $0.50 per million output tokens for Haiku 5.5 below 100,000 prompt tokens, with the Batch API at half price. OpenAI lists GPT-6 Luna at the [same $0.10 and $0.50](https://developers.openai.com/api/docs/pricing).

### Why batching helps the CLIs

The CLIs are coding agents, so each call carries their own instructions and tools. That overhead was larger than the image:

- Claude Code used about 3,800 to 4,000 input tokens for one image, against roughly 950 for each extra image in a batch. The batch calls also reported about 1,300 input tokens that look like a second, internal request. This was with a replaced system prompt and no tools except the structured-output one. When an identical request was repeated, most of it came from the prompt cache and the cost fell from about $0.0008 to $0.0002.
- Codex used about 14,400 to 14,600 input tokens for one image and 22,100 for nine. None of the single-image calls reused the cache.

At these rates, 1,000 images in batches of nine would cost about $0.30 with either CLI, if billed at API prices.

### On a subscription

Signed in with a plan, neither CLI bills per call. They use up the plan's allowance:

- Anthropic says `claude -p` [draws from the subscription's limits](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan). It publishes no per-image figure, so the share used per file could not be established.
- OpenAI estimates [350 to 3,000 GPT-6 Luna messages per five hours](https://developers.openai.com/codex/pricing) on Plus and Standard Business, shared with the person's other Codex use, and weekly limits may also apply.

A large folder would therefore compete with the person's coding work.

## Running the CLIs without interaction

**Claude Code.** `claude -p` accepts a prompt, `--output-format json`, and [`--json-schema`](https://code.claude.com/docs/en/headless). The result arrives in `structured_output`, and the docs warn that the field can be missing. Images can be sent inline as base64 with `--input-format stream-json`, so the model needs no file access. The tests used:

```text
claude -p --model claude-haiku-5-5 --effort low --safe-mode --tools "" --strict-mcp-config
  --no-session-persistence --system-prompt "…" --input-format stream-json
  --output-format stream-json --verbose --json-schema '…'
```

The documented lean mode for scripts, `--bare`, [does not use a subscription sign-in](https://code.claude.com/docs/en/headless#start-faster-with-bare-mode) and is due to become the default for `-p`. A tool relying on the plan sign-in would need to watch for that change.

**Codex.** [`codex exec`](https://developers.openai.com/codex/noninteractive) takes images with `-i`, a schema with `--output-schema`, and reports tokens with `--json`. It reuses the saved sign-in. The docs recommend API keys for automation. `--ephemeral` stops it saving session files. `--ignore-user-config` keeps a person's settings out of the run, but it also drops any custom API endpoint their account needs, which is what broke the first test call.

Codex kept its shell tool in these tests. Its read-only sandbox stops it changing files, but it could still run commands and read them. The installed version lists a `shell_tool` feature that `--disable` should turn off. That was not tested.

**Terms.** Anthropic says developers may not [route requests through plan credentials on behalf of their users](https://code.claude.com/docs/en/legal-and-compliance), and also that this does not stop a person signing in to the unmodified Claude Code program with their own subscription. converto starting a person's own copy looks closer to the second case, but the page does not address it directly. Ask Anthropic before shipping it.

**API instead.** This gives the leanest requests and the clearest terms, but each person needs a key and billing. Anthropic's official Rust SDK is [in beta](https://platform.claude.com/docs/en/cli-sdks-libraries/sdks/rust) and async only, which cuts against converto's preference for blocking code. OpenAI lists [no official Rust SDK](https://developers.openai.com/api/docs/libraries), only community ones. A blocking HTTP client would do for either.

## Formats and sizes

| Format | Claude API | Claude Code, measured | OpenAI API | Codex, measured | Apple on-device, measured |
| --- | --- | --- | --- | --- | --- |
| JPEG | yes | works | yes | works | works |
| WebP | yes | works | yes | works | works |
| HEIC | not listed | works, undocumented | not listed | not read directly | works |
| JPEG XL | not listed | empty result, reported as success | not listed | not read directly, wrong name | works |

- Anthropic accepts [JPEG, PNG, GIF, and WebP](https://platform.claude.com/docs/en/build-with-claude/vision), up to 10 MB once base64-encoded and 8,000 × 8,000 pixels. It allows up to 600 images per request on models with a 1M context, with a tighter pixel limit above 20 images.
- Haiku 5.5 is in the high-resolution tier, so a large photo costs up to 4,784 visual tokens. Reducing it to about 1,024 pixels first cuts that to roughly 1,000.
- OpenAI accepts [PNG, JPEG, WebP, and non-animated GIF](https://developers.openai.com/api/docs/guides/images-vision), up to 1,500 images and 512 MB per request. Codex [reduces images to 2,048 pixels](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/utils/image/src/lib.rs#L28) by default when resizing for a prompt.
- Claude Code's own file-reading tool [refuses `.heic`](https://code.claude.com/docs/en/tools-reference), so the HEIC success applies only to an image sent inline and should not be relied on.

The Codex call that was given HEIC and JPEG XL together is the clearest warning. Instead of reporting an error, the model tried ImageMagick, `djxl`, FFmpeg, and Python from the shell. It used 313,000 input tokens, most of them cached, took 34 seconds, and called the opera house a "coastal landscape". At API prices that is about $0.008, some 13 times the cost of naming two images in a batch.

converto should therefore always send a small JPEG that it made itself, never the original or the finished file. It already decodes each image, so this costs little.

### Video

None of the three takes a video file for this. Two forms worked:

- **One sheet of four evenly spaced frames.** All three recognised the red panda. The sheet's own shape can leak into the name, though: Claude added `grid` in one batch and `collage` in the other, and Codex once wrote `red-pandas` for a single animal. The prompt should say that the image is several frames of one video.
- **Several frames in one request.** The on-device model took three frames in one prompt (425 tokens, 2.0 seconds) and answered `red panda-eating-leaves`.

A sheet costs the same as one still. Neither form uses sound, and a few frames will miss anything brief. Only one clip was tested.

## How good and how repeatable the names are

| Picture | Claude, two batches | Codex, two batches | On-device, most likely choice each time |
| --- | --- | --- | --- |
| Lighthouse at sunset | `lighthouse-at-sunset-over-rocky-coast` (both) | `lighthouse-at-sunset`, `lighthouse-over-rocky-coast-at-sunset` | `sunset-coast-lighthouse` |
| Fox leaping at a vole | `red-fox-leaping-to-catch-mouse`, `red-fox-leaping-catching-mouse` | `fox-leaping-at-prey`, `fox-pouncing-on-small-rodent` | `fox-running-in-grass` |
| Fox drinking | `red-fox-drinking-from-pond` (both) | `fox-drinking-from-water`, `fox-drinking-from-stream` | `fox in water` |
| Sydney Opera House, close up | `curved-white-tiled-roof-detail`, `curved-white-tiled-building-roof` | `curved-modern-building-roof`, `sydney-opera-house-against-blue-sky` | `sydney-opera-house` |
| Food display | `assorted-whole-foods-still-life` (both) | `assorted-food-and-ingredients`, `assorted-foods-and-fresh-produce` | `food-display` |
| Restaurant receipt | `mountain-hotel-restaurant-receipt`, `swiss-restaurant-receipt-chf` | `restaurant-meal-receipt`, `restaurant-receipt-on-wooden-table` | `receipt-berghotel-grosse-scheidegg` |
| Website screenshot | `mahara-demo-site-dashboard-screenshot` (both) | `mahara-portfolio-dashboard`, `mahara-portfolio-demo-website` | `create-share-engage` |
| Sunset at sea | `red-sun-setting-over-sea`, `red-sunset-over-calm-sea` | `sun-setting-over-ocean` (both) | `sunset-over-ocean` |
| Red panda video | `red-panda-eating-bamboo-grid`, `red-panda-eating-bamboo-collage` | `red-panda-in-bamboo`, `red-pandas-eating-bamboo` | `red-panda-in-tree` |

The opera house was sent as JPEG in the first batch and WebP in the second. Everything else was identical.

- **Repeatability.** Between batches, Claude kept 4 of 9 names and Codex kept 1 of 9. Sent alone and then repeated, Claude gave the same name for 2 of 2 images, and Codex for 0 of 2.
- **Alone or together.** Names were about as good in a batch as alone, with no names assigned to the wrong picture. Grouping still changed the wording.
- **On-device.** Two ordinary runs agreed on 4 of 9 names. With "greedy" sampling, which always takes the most likely choice, two runs agreed on 9 of 9. Even so, the WebP copy of the opera house got a different name from the JPEG, HEIC, and JPEG XL copies. A system update can also change the model, since Apple [updates it with the operating system](https://developer.apple.com/documentation/foundationmodels/detecting-available-apple-foundation-models).
- **Format.** The on-device model ignored parts of the request, returning two-word names and sometimes spaces. converto would have to clean, shorten, and de-duplicate every name whichever model produced it.

No setting offers a guarantee here. Haiku 5.5 [rejects non-default sampling settings](https://platform.claude.com/docs/en/models/haiku-5-5/migration-guide), so repeated runs cannot be pinned down that way. The dependable approach is to name a file once, record the result, and never ask again.

## What leaves the machine, and for how long

Both cloud routes send the image itself, the prompt, and the reply. Stripping metadata first keeps location and camera details out, but not faces, documents, or addresses that are visible in the picture.

| Route | Kept for | Used for training |
| --- | --- | --- |
| Claude Code, personal plan | [30 days, or 5 years if model improvement is on](https://code.claude.com/docs/en/data-usage) | if that setting is on |
| Claude Code, Team, Enterprise, or API key | [30 days by default](https://code.claude.com/docs/en/data-usage) | no, unless opted in |
| Anthropic API | [not kept by default, except 30 days for certain models](https://platform.claude.com/docs/en/manage-claude/api-and-data-retention), and Haiku 5.5 is not among those named. Batch API: 29 days | no, unless permitted |
| Codex, personal ChatGPT plan | no fixed period found for local Codex runs | [follows the account's ChatGPT training setting](https://help.openai.com/en/articles/5722486-how-your-data-is-used-to-improve-model-performance) |
| OpenAI API | [up to 30 days for abuse monitoring](https://developers.openai.com/api/docs/guides/your-data) | no, unless opted in |
| Apple on-device model | runs on the Mac | not sent |

Anthropic's two pages differ for API use: the Claude Code page gives 30 days, while the API page says content is not kept by default. Treat 30 days as the safe assumption.

Claude Code also keeps [plain-text transcripts on disk for 30 days](https://code.claude.com/docs/en/data-usage) unless `--no-session-persistence` is passed.

## On-device on macOS

**Vision** classifies an image into a [fixed list of 1,303 labels](https://developer.apple.com/documentation/vision/vnclassifyimagerequest) (the count is in the SDK header). After the first image, it took about 7 milliseconds per JPEG and up to 63 for the other formats, all of which it opened. It gives labels, not names: the opera house came back as `outdoor, blue_sky, sky, structure, building, skyscraper`, and the red panda's labels included `rodent` but no panda. That suits search tags better than filenames. Rust can call it without Swift through [`objc2-vision`](https://docs.rs/objc2-vision).

**Foundation Models** is Apple's built-in language model. Since macOS 27 it [accepts images](https://developer.apple.com/documentation/foundationmodels/analyzing-images-with-multimodal-prompting), scales and converts them itself, and can fill in a typed result. It needs an [eligible Mac](https://developer.apple.com/documentation/foundationmodels/detecting-available-apple-foundation-models) and may be unavailable while the model downloads. Safety filters can [refuse an image](https://developer.apple.com/documentation/foundationmodels/improving-the-safety-of-generative-model-output). None of the samples was refused.

It is a Swift-only framework, so a Rust CLI has three ways in:

1. **A small Swift bridge compiled into converto.** The test program was about 55 lines and built to 115 KB. The build needs Xcode's macOS 27 SDK, and older systems need a fallback.
2. **An existing crate.** [`fm-rs`](https://github.com/blacktop/fm-rs) 0.4.0 documents image attachments. [`foundation-models`](https://github.com/doom-fish/foundation-models-rs) 0.12.4 is a similar crate whose README does not mention image input. Both are young projects, and neither was tried.
3. **Apple's `fm` command, included with macOS 27.** It takes `--image` and `--schema`, so it looks ideal for a Rust CLI. However, an administrator must first run `sudo fm license`, and its terms forbid programmatic access to Apple's models "except as expressly permitted". It was not licensed on the test machine and was not run. Whether another tool may drive it is unclear.

Nothing equivalent ships with Linux, so this would be a macOS-only extra.

## Recommendation

**No for v1.** Three reasons weigh more than the low cost:

1. Renaming is a separate job from shrinking. It can break links, albums, and sidecar files, and it throws away any date or sequence number held in the old name.
2. Names change between runs, so a repeated or resumed run is only stable if converto keeps a record of what it named.
3. The cloud route means uploading people's photos. That calls for clear consent, and it is a lot of weight for an optional extra.

If it returns later, a sound first version would be macOS only, off by default, and on-device. It would send a small JPEG, use greedy sampling, clean the result, keep the original name's date or number, show a preview, and write an undo record. A cloud model could follow as a second choice, using batches of about ten.

## Not established

- How often names are wrong. Nine samples are too few, and none was a personal photo, a portrait, or a near-identical burst.
- How much of a Claude plan's allowance one image uses.
- API speed, and API behaviour with HEIC or JPEG XL.
- How long OpenAI keeps local Codex runs made with a personal plan.
- On-device speed and quality on smaller Macs, which may run Apple's 3-billion-parameter model instead of the 20-billion-parameter one.
- Whether Apple's or Anthropic's terms allow converto to drive `fm` or a person's own Claude Code.

## Samples

From Wikimedia Commons. The pictures are not reproduced here.

- [Osmussaar. Lighthouse.](https://commons.wikimedia.org/wiki/File:Osmussaar._Lighthouse..jpg), Aleksandr Abrosimov, CC BY-SA 3.0 EE
- [Red fox catches a vole](https://commons.wikimedia.org/wiki/File:Red_fox_catches_a_vole_-_Tolyatti,_Russia.jpg), Andrey Gulivanov, CC BY 2.0
- [Red Fox drinking from a lake](https://commons.wikimedia.org/wiki/File:Red_Fox_drinking_from_a_lake_in_Gennevilliers,_France.jpg), Alexis Lours, CC BY 4.0
- [Sydney Opera House](https://commons.wikimedia.org/wiki/File:Sydney_(AU),_Opera_House_--_2019_--_3054.jpg), Dietmar Rabich, CC BY-SA 4.0
- [Good Food Display](https://commons.wikimedia.org/wiki/File:Good_Food_Display_-_NCI_Visuals_Online.jpg), unknown author, via NCI Visuals Online, public domain
- [ReceiptSwiss](https://commons.wikimedia.org/wiki/File:ReceiptSwiss.jpg), Audrius Meskauskas, CC BY-SA 3.0
- [Mahara software dashboard](https://commons.wikimedia.org/wiki/File:Mahara_software_dashboard.png), CC0
- [Sunset 2007-1](https://commons.wikimedia.org/wiki/File:Sunset_2007-1.jpg), Alvesgaspar, CC BY-SA 3.0
- [Ailurus fulgens 01](https://commons.wikimedia.org/wiki/File:Ailurus_fulgens_01.ogv) (video), MatthiasKabel, CC BY-SA 3.0
