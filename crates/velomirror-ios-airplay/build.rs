fn main() {
    let playfair_dir = "third_party/playfair";
    let sources = [
        "playfair.c",
        "hand_garble.c",
        "modified_md5.c",
        "omg_hax.c",
        "sap_hash.c",
    ];

    let mut build = cc::Build::new();
    build.include(playfair_dir).warnings(false);

    for src in sources {
        let path = format!("{playfair_dir}/{src}");
        println!("cargo:rerun-if-changed={path}");
        build.file(path);
    }
    println!("cargo:rerun-if-changed={playfair_dir}/playfair.h");
    println!("cargo:rerun-if-changed={playfair_dir}/omg_hax.h");

    build.compile("playfair");
}
