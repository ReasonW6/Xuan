use std::collections::BTreeSet;
use std::path::Path;

use pinyin::ToPinyinMulti;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::core::PCSTR;

/// The functions of the shaders for glass that are entered from outside.
const SHADERS: [(&str, &str); 6] = [
    ("cover", "vs_5_0"),
    ("merge", "ps_5_0"),
    ("halve", "ps_5_0"),
    ("frost", "ps_5_0"),
    ("lens", "ps_5_0"),
    ("lean", "ps_5_0"),
];

fn main() {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=src/ui/glass.hlsl");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon_with_id("assets/xuan.ico", "1")
        .set_icon_with_id("assets/xuan-paused.ico", "2")
        .set("ProductName", "Xuan")
        .set("FileDescription", "Xuan")
        .set("LegalCopyright", "")
        .set_manifest_file("assets/xuan.manifest");
    resource
        .compile()
        .expect("resource compiler of the Windows SDK");

    // Only the panel needs these, and only later. The background process should stay small, and the
    // panel should start fast.
    for library in [
        "coremessaging.dll",
        "magnification.dll",
        "normaliz.dll",
        "winhttp.dll",
        "ws2_32.dll",
    ] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");

    let source = std::fs::read("src/ui/glass.hlsl").expect("source of the shaders");
    let folder = std::env::var("OUT_DIR").expect("OUT_DIR");
    for (name, target) in SHADERS {
        let code = compile(&source, name, target).unwrap_or_else(|error| panic!("{name}: {error}"));
        std::fs::write(Path::new(&folder).join(format!("{name}.cso")), code).expect("OUT_DIR");
    }
    std::fs::write(Path::new(&folder).join("readings.rs"), readings()).expect("OUT_DIR");
}

/// How Chinese characters are read, as tables that are small and need no work at the start. Of a
/// character with many readings only the most common ones are kept.
fn readings() -> String {
    const FIRST: char = '\u{4e00}';
    const LAST: char = '\u{9fff}';
    const MOST: usize = 3;
    let of = |character: char| {
        let mut readings: Vec<String> = Vec::new();
        for reading in character.to_pinyin_multi().into_iter().flatten() {
            // On a keyboard, that letter is a V, but many write a U before an E.
            let reading = reading.plain().replace('ê', "e");
            let typed = [reading.replace('ü', "v"), reading.replace("üe", "ue")];
            for typed in typed {
                if typed.is_ascii() && !readings.contains(&typed) {
                    readings.push(typed);
                }
            }
        }
        // The table has only "n" and "ng" for it, but this is how it is typed.
        if character == '嗯' {
            readings.insert(0, "en".to_owned());
        }
        readings.truncate(MOST);
        readings
    };
    let all: Vec<Vec<String>> = (FIRST..=LAST).map(of).collect();
    let syllables: Vec<&String> = all
        .iter()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sets: Vec<&Vec<String>> = all.iter().collect::<BTreeSet<_>>().into_iter().collect();
    let numbers: Vec<Vec<usize>> = sets
        .iter()
        .map(|set| {
            let number = |reading: &String| syllables.binary_search(&reading).expect("syllable");
            let nothing = std::iter::repeat_n(syllables.len(), MOST - set.len());
            set.iter().map(number).chain(nothing).collect()
        })
        .collect();
    let letters: Vec<u32> = sets
        .iter()
        .map(|set| {
            let letter = |reading: &String| 1 << (reading.as_bytes()[0] - b'a');
            set.iter().map(letter).fold(0, |all, one: u32| all | one)
        })
        .collect();
    let characters: Vec<usize> = all
        .iter()
        .map(|set| sets.binary_search(&set).expect("set"))
        .collect();
    format!(
        "static SYLLABLES: [&str; {}] = {syllables:?};\n\
         static SETS: [[u16; {MOST}]; {}] = {numbers:?};\n\
         static LETTERS: [u32; {}] = {letters:?};\n\
         static CHARACTERS: [u16; {}] = {characters:?};\n",
        syllables.len(),
        sets.len(),
        letters.len(),
        characters.len(),
    )
}

/// Compiling them at every start of the panel would take longer than all the rest of it.
fn compile(source: &[u8], name: &str, target: &str) -> Result<Vec<u8>, String> {
    let bytes = |blob: ID3DBlob| unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    };
    let [name, target] = [name, target].map(|text| format!("{text}\0"));
    let (mut code, mut errors) = (None, None);
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(name.as_ptr()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    match (result, code) {
        (Ok(()), Some(code)) => Ok(bytes(code)),
        (result, _) => Err(errors.map_or(format!("{result:?}"), |errors| {
            String::from_utf8_lossy(&bytes(errors)).into_owned()
        })),
    }
}
