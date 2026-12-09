#![no_main]

use std::path::Path;

use emet::manifest::{EmetManifest, find_manifest_root_with_provider, parse_toml};
use emet::vfs::MemorySourceProvider;
use emet_fuzz::{MAX_FUZZ_LEN, lossy_utf8_capped};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let data = &data[..data.len().min(MAX_FUZZ_LEN)];
    let src = lossy_utf8_capped(data);

    let _ = parse_toml("emet.toml", &src);
    let _ = EmetManifest::parse("emet.toml", &src);

    let provider = MemorySourceProvider::new().with_file("emet.toml", &src);
    let _ = find_manifest_root_with_provider(Path::new("src/main.emet"), &provider);
});
