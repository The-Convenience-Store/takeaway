macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[$((
            concat!("product/", $name, ".svg"),
            include_bytes!(concat!("icons/", $name, ".svg")),
        )),*];
    };
}

// Regenerate Hugeicons with `node apps/desktop-gpui/src/product/export-icons.mjs`.
icons!(
    "AlertCircleIcon",
    "ArrowDown01Icon",
    "ArrowRight01Icon",
    "ArrowRight02Icon",
    "AudioWaveformIcon",
    "BellIcon",
    "BookOpen01Icon",
    "CancelCircleIcon",
    "ChartLineData01Icon",
    "CheckIcon",
    "CheckmarkCircle02Icon",
    "CodeIcon",
    "CopyIcon",
    "CreditCardIcon",
    "Cursor01Icon",
    "Download01Icon",
    "ExternalLinkIcon",
    "GitMergeIcon",
    "GitPullRequestIcon",
    "LoaderCircleIcon",
    "LockPasswordIcon",
    "Message01Icon",
    "Mic01Icon",
    "PlusIcon",
    "RadioButtonIcon",
    "RefreshIcon",
    "Settings02Icon",
    "ShieldCheckIcon",
    "SparkleIcon",
    "Sun01Icon",
    "TakeawayMark",
    "TrashIcon",
    "TriangleAlertIcon",
    "UserIcon",
    "UserAdd01Icon",
    "Video01Icon",
    "VolumeHighIcon",
    "XIcon",
);

const IMAGES: &[(&str, &[u8])] = &[
    // The Google Meet mark rasterized at 128px, glow filter included.
    (
        "product/GoogleMeet.png",
        include_bytes!("icons/GoogleMeet.png"),
    ),
    // The OpenCode mark.
    (
        "product/OpenCodeLight.svg",
        include_bytes!("icons/OpenCodeLight.svg"),
    ),
    (
        "product/OpenCodeDark.svg",
        include_bytes!("icons/OpenCodeDark.svg"),
    ),
    (
        "product/TakeawayIcon.png",
        include_bytes!("../../assets/product/takeaway-icon.png"),
    ),
];

macro_rules! provider_logos {
    ($($name:literal),* $(,)?) => {
        /// Lobe logos exported by `export-provider-icons.mjs`.
        const PROVIDER_LOGOS: &[(&str, &[u8])] = &[$((
            concat!("product/providers/", $name, ".svg"),
            include_bytes!(concat!("icons/providers/", $name, ".svg")),
        )),*];
    };
}

provider_logos!(
    "alibaba_cloud",
    "amazon_bedrock",
    "anthropic",
    "apple_foundation",
    "apple_speech",
    "assemblyai",
    "aws_transcribe",
    "azure_ai",
    "azure_openai",
    "azure_speech",
    "cerebras",
    "claude",
    "cloudflare_workers_ai",
    "cohere",
    "cursor",
    "dashscope",
    "deepseek",
    "elevenlabs",
    "fireworks",
    "google_cloud",
    "google_generative_ai",
    "google_vertex_ai",
    "groq",
    "lmstudio",
    "mistral",
    "moonshot",
    "nvidia",
    "ollama",
    "openai",
    "openrouter",
    "siliconflow",
    "together",
    "xai",
    "zai",
);

macro_rules! brand_images {
    ($(($id:literal, $file:literal)),* $(,)?) => {
        /// Provider brand image sources by provider id.
        pub const BRAND_IMAGES: &[(&str, &str, &[u8])] = &[$((
            $id,
            concat!("product/brands/", $file),
            include_bytes!(concat!("../../assets/product/brands/", $file)),
        )),*];
    };
}

brand_images!(
    ("deepgram", "deepgram-mark.svg"),
    ("gradium", "gradium-icon.svg"),
    ("revai", "revai-mark.svg"),
    ("cartesia", "cartesia-mark.svg"),
    ("gladia", "gladia-mark.svg"),
    ("smallestai", "smallestai-mark.svg"),
    ("speechmatics", "speechmatics-mark.svg"),
    ("alebex", "alebex-icon.svg"),
    ("meta", "model-icons/meta-logo.svg"),
    ("unsloth", "unsloth-mark.png"),
    ("venice", "venice.png"),
    ("inworld", "inworld-icon.png"),
    ("modulate", "modulate-icon.png"),
    ("nari", "nari-icon.png"),
    ("wisprflow", "wispr-flow-icon.png"),
    ("soniox", "soniox-black.png"),
    ("pyannote", "pyannote-logo-black.png"),
    ("aquavoice", "aquavoice-black.png"),
    ("github", "github-icon.svg"),
    ("apple-reminders", "apple-reminders.png"),
);

pub fn load(path: &str) -> Option<&'static [u8]> {
    ICONS
        .iter()
        .chain(IMAGES)
        .chain(PROVIDER_LOGOS)
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
        .or_else(|| {
            BRAND_IMAGES
                .iter()
                .find(|(_, name, _)| *name == path)
                .map(|(_, _, bytes)| *bytes)
        })
}

pub fn paths() -> impl Iterator<Item = &'static str> {
    ICONS
        .iter()
        .chain(IMAGES)
        .chain(PROVIDER_LOGOS)
        .map(|(name, _)| *name)
        .chain(BRAND_IMAGES.iter().map(|(_, name, _)| *name))
}
