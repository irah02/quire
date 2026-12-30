# quire-voice

What reads aloud in Quire: English text becomes speech on the computer itself, and each word is known as it is heard.

- `words/`: how words are said. The rules are Misaki's (Apache-2.0), in the Rust version of voice-g2p (MIT); see `licenses/`.
- `voice.rs`: runs the voice, [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M) (Apache-2.0).
- `sound.rs`, `reader.rs`: plays it, sentence after sentence.
- `files.rs`: what is downloaded once, with checksums: the voice, Misaki's dictionaries and NLTK's word types.

Tests that need the downloaded voice run when `QUIRE_VOICE` names its folder.
