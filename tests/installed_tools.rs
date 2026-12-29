use std::path::Path;

use crate::tools::{read, tool_command};

fn run(folder: &Path, tool: &str, args: &[&str]) -> String {
    let output = read(tool_command(tool).args(args).current_dir(folder));
    output.trim().to_owned()
}

#[test]
fn every_installed_tool_encodes_or_decodes_a_tiny_file() {
    let folder = tempfile::tempdir().unwrap();
    let run = |tool: &str, args: &[&str]| run(folder.path(), tool, args);
    let generate = |encoder_args: &[&str], file: &str| {
        let source = [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=1:rate=5:size=128x96",
        ];
        run("ffmpeg", &[&source, encoder_args, &[file]].concat());
    };
    let decoded = |file: &str| {
        let fields = "stream=codec_name,width,height,nb_read_frames";
        run(
            "ffprobe",
            &[
                "-count_frames",
                "-show_entries",
                fields,
                "-of",
                "csv=p=0",
                file,
            ],
        )
    };

    let x265 = ["-c:v", "libx265", "-x265-params", "log-level=warning"];
    generate(&x265, "h265.mp4");
    assert_eq!(decoded("h265.mp4"), "hevc,128,96,5");

    generate(&["-c:v", "libsvtav1"], "av1.mp4");
    assert_eq!(decoded("av1.mp4"), "av1,128,96,5");

    generate(&["-frames:v", "1", "-update", "1"], "still.png");

    run("cjxl", &["--quiet", "still.png", "still.jxl"]);
    run("djxl", &["--quiet", "still.jxl", "from-jxl.png"]);
    assert_eq!(decoded("from-jxl.png"), "png,128,96,1");

    run("cwebp", &["-quiet", "still.png", "-o", "still.webp"]);
    run("dwebp", &["-quiet", "still.webp", "-o", "from-webp.png"]);
    assert_eq!(decoded("from-webp.png"), "png,128,96,1");

    run("heif-enc", &["still.png", "-o", "still.heic"]);
    run("heif-dec", &["still.heic", "from-heic.png"]);
    assert_eq!(decoded("from-heic.png"), "png,128,96,1");

    generate(&[], "animated.gif");
    run(
        "gif2webp",
        &["-quiet", "animated.gif", "-o", "animated.webp"],
    );
    run(
        "webpmux",
        &["-get", "frame", "1", "animated.webp", "-o", "frame.webp"],
    );
    run("dwebp", &["-quiet", "frame.webp", "-o", "from-gif.png"]);
    assert_eq!(decoded("from-gif.png"), "png,128,96,1");
}
