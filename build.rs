use std::path::Path;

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
