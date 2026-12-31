//! The files the voice consists of. They are fetched once, when someone first
//! has something read aloud, and are the same for everyone.

/// One of the files, as it must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File {
    pub name: &'static str,
    pub address: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// Someone who can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Person {
    /// As the voice files call them.
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
}

/// The voice, its dictionaries, and everyone who can speak with it. Every
/// address names one fixed revision.
pub const FILES: &[File] = &[
    File {
        name: "kokoro.onnx",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/onnx/model_fp16.onnx",
        size: 163_234_740,
        sha256: "ba4527a874b42b21e35f468c10d326fdff3c7fc8cac1f85e9eb6c0dfc35c334a",
    },
    File {
        name: "us_gold.json",
        address: "https://raw.githubusercontent.com/hexgrad/misaki/fba1236595f2d2bf21d414ba6e57d25256afada3/misaki/data/us_gold.json",
        size: 3_000_469,
        sha256: "dc414872a49a28ae6c141463d502fd945f3b2fde040484fdc47d00cc4612686f",
    },
    File {
        name: "us_silver.json",
        address: "https://raw.githubusercontent.com/hexgrad/misaki/fba1236595f2d2bf21d414ba6e57d25256afada3/misaki/data/us_silver.json",
        size: 3_099_517,
        sha256: "de8f67be911bb6c659187b4a65fd966b6a30e56350e0f790d763210b053ac475",
    },
    File {
        name: "tagger.zip",
        address: "https://raw.githubusercontent.com/nltk/nltk_data/304a3c5432dd2fe08ae8b436dc6eec54c3593445/packages/taggers/averaged_perceptron_tagger_eng.zip",
        size: 1_539_115,
        sha256: "6025f530624335c67d6547d44757b357b4e79bae030a0383e9887a92c1718f0b",
    },
    File {
        name: "af_bella.bin",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/voices/af_bella.bin",
        size: 522_240,
        sha256: "f69d836209b78eb8c66e75e3cda491e26ea838a3674257e9d4e5703cbaf55c8b",
    },
    File {
        name: "af_heart.bin",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/voices/af_heart.bin",
        size: 522_240,
        sha256: "d583ccff3cdca2f7fae535cb998ac07e9fcb90f09737b9a41fa2734ec44a8f0b",
    },
    File {
        name: "bf_emma.bin",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/voices/bf_emma.bin",
        size: 522_240,
        sha256: "669fe0647f9dd04fcab92f1439a40eeb4c8b4ab1f82e4996fe3d918ce4a63b73",
    },
    File {
        name: "am_michael.bin",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/voices/am_michael.bin",
        size: 522_240,
        sha256: "1d1f21dd8da39c30705cd4c75d039d265e9bc4a2a93ed09bc9e1b1225eb95ba1",
    },
    File {
        name: "am_fenrir.bin",
        address: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/1939ad2a8e416c0acfeecc08a694d14ef25f2231/voices/am_fenrir.bin",
        size: 522_240,
        sha256: "c27989f741f7ee34d273a39d8a595cc0837d35f5ced9a29b7cc162614616df43",
    },
];

/// Who can read, the usual one first.
pub const PEOPLE: &[Person] = &[
    Person { id: "af_bella", name: "Bella", about: "American, lively" },
    Person { id: "af_heart", name: "Heart", about: "American, warm" },
    Person { id: "bf_emma", name: "Emma", about: "British" },
    Person { id: "am_michael", name: "Michael", about: "American, calm" },
    Person { id: "am_fenrir", name: "Fenrir", about: "American, deep" },
];

pub(crate) const MODEL: &str = "kokoro.onnx";
pub(crate) const GOLD: &str = "us_gold.json";
pub(crate) const SILVER: &str = "us_silver.json";
pub(crate) const TAGGER: &str = "tagger.zip";

/// The files that aren't in `folder` yet. Files get their name only once they
/// are complete, so size is all there is to look at.
pub fn missing(folder: &std::path::Path) -> Vec<File> {
    let there = |f: &File| std::fs::metadata(folder.join(f.name)).is_ok_and(|m| m.len() == f.size);
    FILES.iter().filter(|f| !there(f)).copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyone_who_can_read_has_a_file() {
        assert!(PEOPLE.iter().all(|p| FILES.iter().any(|f| f.name == format!("{}.bin", p.id))));
        for name in [MODEL, GOLD, SILVER, TAGGER] {
            assert!(FILES.iter().any(|f| f.name == name), "{name}");
        }
        assert!(FILES.iter().all(|f| f.address.starts_with("https://") && f.sha256.len() == 64));
        assert_eq!(missing(std::path::Path::new("/nowhere")).len(), FILES.len());
    }
}
