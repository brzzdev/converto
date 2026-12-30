/// What a file is, going by its contents alone.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Format {
    Asf,
    Avi,
    Avif,
    Bmp,
    Cr3,
    Crw,
    Dng,
    Flv,
    Gif,
    /// Known to hold what a HEIC does.
    Heic,
    /// A HEIC, or another kind of picture stored the same way.
    Heif,
    Jpeg,
    JpegXl,
    Matroska,
    /// Or a MOV or 3GP, which have the same structure.
    Mp4,
    MpegPs,
    MpegTs,
    Mrw,
    Orf,
    Png,
    Raf,
    /// One that isn't stored as TIFF, and has no extension that's sure to be right.
    Raw,
    RawOrTiff,
    Tiff,
    WebM,
    WebP,
    X3f,
}

impl Format {
    /// The extension that its files usually have, if there's one that's sure to be right.
    #[must_use]
    pub const fn usual_extension(self) -> Option<&'static str> {
        Some(match self {
            Self::Asf => "wmv",
            Self::Avi => "avi",
            Self::Avif => "avif",
            Self::Bmp => "bmp",
            Self::Cr3 => "cr3",
            Self::Crw => "crw",
            Self::Dng => "dng",
            Self::Flv => "flv",
            Self::Gif => "gif",
            Self::Heic => "heic",
            Self::Heif => "heif",
            Self::Jpeg => "jpg",
            Self::JpegXl => "jxl",
            Self::Matroska => "mkv",
            Self::MpegPs => "mpg",
            Self::MpegTs => "ts",
            Self::Mrw => "mrw",
            Self::Orf => "orf",
            Self::Png => "png",
            Self::Raf => "raf",
            Self::Tiff => "tif",
            Self::WebM => "webm",
            Self::WebP => "webp",
            Self::X3f => "x3f",
            Self::Mp4 | Self::Raw | Self::RawOrTiff => return None,
        })
    }

    /// The other extensions that a file can have without being misnamed.
    pub(super) const fn other_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Asf => &["asf"],
            Self::Heic => &["heif", "hif"],
            Self::Heif => &["avif", "heic", "hif"],
            Self::Jpeg => &["jfif", "jpe", "jpeg"],
            Self::Mp4 => &["3g2", "3gp", "m4v", "mov", "mp4"],
            Self::MpegPs => &["mpe", "mpeg", "vob"],
            Self::MpegTs => &["m2ts", "mpe", "mpeg", "mpg", "mts"],
            Self::Png => &["apng"],
            Self::RawOrTiff => &["tif", "tiff"],
            Self::Tiff => &["tiff"],
            Self::WebM => &["mkv"],
            _ => &[],
        }
    }
}
