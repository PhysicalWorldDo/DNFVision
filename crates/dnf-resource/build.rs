fn main() {
    println!("cargo:rerun-if-changed=vendor/texture");
    cc::Build::new()
        .cpp(true)
        .file("vendor/texture/src/bc7.cpp")
        .include("vendor/texture/src")
        .warnings(false)
        .flag_if_supported("/EHsc")
        .std("c++14")
        .compile("dnfvision_texture");
}
