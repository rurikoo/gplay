use configparser::ini::Ini;
use googleplay_protobuf::{
    AndroidBuildProto, AndroidCheckinProto, DeviceConfigurationProto, DeviceFeature,
};

const FINSKY_AGENT: &str = "Android-Finsky";
const FINSKY_API: &str = "3";
const FINSKY_IS_WIDE_SCREEN: &str = "0";

#[derive(Debug, Clone)]
pub(crate) struct DeviceProfile {
    pub device_configuration: DeviceConfigurationProto,
    pub android_checkin: AndroidCheckinProto,
    pub build_id: String,
    pub build_device: String,
    pub sdk_version: i32,
    pub gsf_version: i32,
    pub sim_operator: Option<String>,
    pub user_agent: String,
}

pub(crate) fn unescape_property_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(next @ (':' | '=' | '\\' | ' ')) => out.push(next),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn opt_str(config: &Ini, section: &str, key: &str) -> Option<String> {
    config
        .get(section, key)
        .map(|v| unescape_property_value(&v))
}

fn req_str(config: &Ini, section: &str, key: &str) -> Result<String, String> {
    opt_str(config, section, key)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("section '{section}' is missing required key '{key}'"))
}

fn opt_i32(config: &Ini, section: &str, key: &str) -> Result<Option<i32>, String> {
    let parsed = config
        .getint(section, key)
        .map_err(|e| format!("section '{section}' has invalid integer '{key}': {e}"))?;
    parsed
        .map(|v| {
            i32::try_from(v)
                .map_err(|_| format!("section '{section}' key '{key}' overflows i32: {v}"))
        })
        .transpose()
}

fn req_i32(config: &Ini, section: &str, key: &str) -> Result<i32, String> {
    opt_i32(config, section, key)?
        .ok_or_else(|| format!("section '{section}' is missing required integer key '{key}'"))
}

fn opt_bool(config: &Ini, section: &str, key: &str) -> Result<Option<bool>, String> {
    config
        .getbool(section, key)
        .map_err(|e| format!("section '{section}' has invalid boolean '{key}': {e}"))
}

fn req_csv(config: &Ini, section: &str, key: &str) -> Result<Vec<String>, String> {
    let raw = config
        .get(section, key)
        .ok_or_else(|| format!("section '{section}' is missing required key '{key}'"))?;
    Ok(split_csv(&unescape_property_value(&raw)))
}

pub(crate) fn parse_device_profile(config: &Ini, section: &str) -> Result<DeviceProfile, String> {
    let build_id = opt_str(config, section, "Build.ID").unwrap_or_default();
    let vending_version_string =
        opt_str(config, section, "Vending.versionString").unwrap_or_default();
    let vending_version = opt_str(config, section, "Vending.version").unwrap_or_default();
    let build_release = opt_str(config, section, "Build.VERSION.RELEASE").unwrap_or_default();
    let sim_operator = opt_str(config, section, "SimOperator");

    let build_device = req_str(config, section, "Build.DEVICE")?;
    let build_hardware = req_str(config, section, "Build.HARDWARE")?;
    let build_product = req_str(config, section, "Build.PRODUCT")?;
    let build_model = req_str(config, section, "Build.MODEL")?;
    let sdk_version = req_i32(config, section, "Build.VERSION.SDK_INT")?;
    let gsf_version = req_i32(config, section, "GSF.version")?;

    let android_build = AndroidBuildProto {
        id: opt_str(config, section, "Build.FINGERPRINT"),
        product: Some(build_hardware.clone()),
        carrier: opt_str(config, section, "Build.BRAND"),
        radio: opt_str(config, section, "Build.RADIO"),
        bootloader: opt_str(config, section, "Build.BOOTLOADER"),
        device: Some(build_device.clone()),
        sdk_version: Some(sdk_version),
        model: Some(build_model.clone()),
        manufacturer: opt_str(config, section, "Build.MANUFACTURER"),
        build_product: Some(build_product.clone()),
        client: opt_str(config, section, "Client"),
        ota_installed: Some(false),
        google_services: Some(gsf_version),
        ..Default::default()
    };

    let android_checkin = AndroidCheckinProto {
        build: Some(android_build),
        last_checkin_msec: Some(0),
        cell_operator: opt_str(config, section, "CellOperator"),
        sim_operator: sim_operator.clone(),
        roaming: opt_str(config, section, "Roaming"),
        user_number: Some(0),
        ..Default::default()
    };

    let features = req_csv(config, section, "Features")?;
    let device_feature = features
        .iter()
        .map(|name| DeviceFeature {
            name: Some(name.clone()),
            value: Some(0),
        })
        .collect();
    let native_platform = opt_str(config, section, "Platforms")
        .map(|v| split_csv(&v))
        .unwrap_or_default();
    let supported_abis = native_platform.join(";");

    let device_configuration = DeviceConfigurationProto {
        touch_screen: opt_i32(config, section, "TouchScreen")?,
        keyboard: opt_i32(config, section, "Keyboard")?,
        navigation: opt_i32(config, section, "Navigation")?,
        screen_layout: opt_i32(config, section, "ScreenLayout")?,
        has_hard_keyboard: opt_bool(config, section, "HasHardKeyboard")?,
        has_five_way_navigation: opt_bool(config, section, "HasFiveWayNavigation")?,
        screen_density: opt_i32(config, section, "Screen.Density")?,
        gl_es_version: opt_i32(config, section, "GL.Version")?,
        system_shared_library: req_csv(config, section, "SharedLibraries")?,
        system_available_feature: features,
        native_platform,
        screen_width: opt_i32(config, section, "Screen.Width")?,
        screen_height: opt_i32(config, section, "Screen.Height")?,
        system_supported_locale: req_csv(config, section, "Locales")?,
        gl_extension: req_csv(config, section, "GL.Extensions")?,
        device_feature,
        ..Default::default()
    };

    let user_agent = format!(
        "{FINSKY_AGENT}/{vending_version_string} (api={FINSKY_API},versionCode={vending_version},sdk={sdk_version},device={build_device},hardware={build_hardware},product={build_product},platformVersionRelease={build_release},model={build_model},buildId={build_id},isWideScreen={FINSKY_IS_WIDE_SCREEN},supportedAbis={supported_abis})"
    );

    Ok(DeviceProfile {
        device_configuration,
        android_checkin,
        build_id,
        build_device,
        sdk_version,
        gsf_version,
        sim_operator,
        user_agent,
    })
}
