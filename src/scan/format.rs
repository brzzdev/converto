/// What a file is, going by its contents alone.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Format {
    /// Most of these are WMVs, but only their codecs tell which.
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
    pub fn usual_extension(self) -> Option<&'static str> {
        match self {
            Self::Asf | Self::Heif | Self::Mp4 | Self::MpegTs | Self::RawOrTiff => None,
            _ => self.extensions().first().copied(),
        }
    }

    /// Every extension that its files commonly have, with any usual one first.
    pub(super) const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Asf => &["asf", "wmv"],
            Self::Avi => &["avi"],
            Self::Avif => &["avif", "heif", "hif"],
            Self::Bmp => &["bmp"],
            Self::Cr3 => &["cr3"],
            Self::Crw => &["crw"],
            Self::Dng => &["dng"],
            Self::Flv => &["flv"],
            Self::Gif => &["gif"],
            Self::Heic => &["heic", "heif", "hif"],
            Self::Heif => &["heif", "avif", "heic", "hif"],
            Self::Jpeg => &["jpg", "jfif", "jpe", "jpeg"],
            Self::JpegXl => &["jxl"],
            Self::Matroska => &["mkv"],
            Self::Mp4 => &["3g2", "3gp", "m4v", "mov", "mp4"],
            Self::MpegPs => &["mpg", "mpe", "mpeg", "vob"],
            Self::MpegTs => &["m2ts", "mpe", "mpeg", "mpg", "mts", "ts"],
            Self::Mrw => &["mrw"],
            Self::Orf => &["orf"],
            Self::Png => &["png", "apng"],
            Self::Raf => &["raf"],
            Self::Raw => &[],
            Self::RawOrTiff | Self::Tiff => &["tif", "tiff"],
            Self::WebM => &["webm", "mkv"],
            Self::WebP => &["webp"],
            Self::X3f => &["x3f"],
        }
    }
}
