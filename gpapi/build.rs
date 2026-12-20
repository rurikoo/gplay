use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use configparser::ini::Ini;
use prost::Message;

#[path = "src/device_parse.rs"]
mod device_parse;

fn main() {
    println!("cargo:rerun-if-changed=device.properties");
    println!("cargo:rerun-if-changed=src/device_parse.rs");

    let raw = fs::read_to_string("device.properties").expect("failed to read device.properties");
    let mut config = Ini::new();
    config.read(raw).expect("failed to parse device.properties");

    let mut sections = config.sections();
    sections.sort();

    let mut blob = Vec::new();
    let mut code = String::new();
    code.push_str(
        "static DEVICES_BLOB: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/devices.bin\"));\n\n",
    );

    code.push_str("#[cfg(test)]\npub(crate) const BUILTIN_DEVICES: &[&str] = &[\n");
    for section in &sections {
        writeln!(code, "    {section:?},").unwrap();
    }
    code.push_str("];\n\n");

    code.push_str(
        "pub(crate) fn load_builtin_device(codename: &str) -> Option<crate::device_parse::DeviceProfile> {\n",
    );
    code.push_str("    use prost::Message;\n");
    code.push_str("    match codename {\n");

    for section in &sections {
        let profile = device_parse::parse_device_profile(&config, section)
            .unwrap_or_else(|e| panic!("invalid builtin device profile: {e}"));

        let dc_bytes = profile.device_configuration.encode_to_vec();
        let dc_start = blob.len();
        blob.extend_from_slice(&dc_bytes);
        let dc_end = blob.len();

        let ac_bytes = profile.android_checkin.encode_to_vec();
        let ac_start = blob.len();
        blob.extend_from_slice(&ac_bytes);
        let ac_end = blob.len();

        let sim_op = match &profile.sim_operator {
            Some(v) => format!("Some({v:?}.to_owned())"),
            None => "None".to_owned(),
        };

        writeln!(
            code,
            "        {section:?} => Some(crate::device_parse::DeviceProfile {{\n\
             \x20           device_configuration: googleplay_protobuf::DeviceConfigurationProto::decode(&DEVICES_BLOB[{dc_start}..{dc_end}]).expect(\"builtin device_configuration protobuf is valid\"),\n\
             \x20           android_checkin: googleplay_protobuf::AndroidCheckinProto::decode(&DEVICES_BLOB[{ac_start}..{ac_end}]).expect(\"builtin android_checkin protobuf is valid\"),\n\
             \x20           build_id: {:?}.to_owned(),\n\
             \x20           build_device: {:?}.to_owned(),\n\
             \x20           sdk_version: {},\n\
             \x20           gsf_version: {},\n\
             \x20           sim_operator: {sim_op},\n\
             \x20           user_agent: {:?}.to_owned(),\n\
             \x20       }}),",
            profile.build_id,
            profile.build_device,
            profile.sdk_version,
            profile.gsf_version,
            profile.user_agent,
        )
        .unwrap();
    }

    code.push_str("        _ => None,\n    }\n}\n");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    fs::write(out_dir.join("devices.bin"), blob).expect("failed to write devices.bin");
    fs::write(out_dir.join("devices.rs"), code).expect("failed to write devices.rs");
}
