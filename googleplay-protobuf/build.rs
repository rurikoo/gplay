fn main() {
    println!("cargo:rerun-if-changed=protos/GooglePlay.proto");
    prost_build::compile_protos(&["protos/GooglePlay.proto"], &["protos/"])
        .expect("failed to compile GooglePlay.proto");
}
