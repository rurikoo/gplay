<!--- `README.md` is automatically generated from the rustdoc using [`cargo-readme`](https://crates.io/crates/cargo-readme). -->
# `gpapi` - Google Play API for Rust

[![crates.io](https://img.shields.io/crates/v/gpapi.svg)](https://crates.io/crates/gpapi)
[![Documentation](https://docs.rs/gpapi/badge.svg)](https://docs.rs/gpapi)
[![MIT licensed](https://img.shields.io/crates/l/gpapi.svg)](./LICENSE)
[![CI](https://github.com/rurikoo/gplay/actions/workflows/ci.yml/badge.svg)](https://github.com/rurikoo/gplay/actions/workflows/ci.yml)

A library for interacting with the Google Play API.

## Getting Started

There are two ways to authenticate with the Google Play API:

### Option 1: Using OAuth Token (recommended for personal accounts)

First, obtain an OAuth token by visiting the Google
[embedded setup page](https://accounts.google.com/EmbeddedSetup)
and opening the browser debugging console, logging in, and looking for the `oauth_token` cookie
being set on your browser. It starts with `"oauth2_4/"` and can be used once to obtain the
`aas_token`:

```rust
use gpapi::Gpapi;

#[tokio::main]
async fn main() -> Result<(), gpapi::error::Error> {
    let mut api = Gpapi::new("sm_a13_5g", &email)?;
    api.request_aas_token(oauth_token).await?;
    println!("{:?}", api.get_aas_token());
    Ok(())
}
```

Now, set the `aas_token` and log in:

```rust
use gpapi::Gpapi;

#[tokio::main]
async fn main() -> Result<(), gpapi::error::Error> {
    let mut api = Gpapi::new("px_9a", &email)?;
    api.set_aas_token(aas_token);
    api.login().await?;
    Ok(())
}
```

### Option 2: Using AUTH Token directly (for token dispensers)

If you have an AUTH token (e.g., from Aurora Store's token dispenser), use it directly without
going through the OAuth/AAS flow:

```rust
use gpapi::Gpapi;

#[tokio::main]
async fn main() -> Result<(), gpapi::error::Error> {
    let mut api = Gpapi::new("px_9a", &email)?;
    api.set_auth_token(auth_token);
    api.login().await?;
    Ok(())
}
```

## Downloading Apps

```rust
use std::path::Path;
use gpapi::{DownloadOptions, Gpapi};

let details = api.details("com.instagram.android").await?;
println!("{details:?}");

let download_info = api.get_download_info("com.instagram.android", None).await?;
println!("{download_info:?}");

api.download(
    "com.instagram.android",
    None,
    DownloadOptions::default(),
    Path::new("/tmp/testing"),
    None,
)
.await?;
```

## Advanced Options

### Custom Device Properties

Load a custom device properties file (for example exported from Aurora Store's spoof manager):

```rust
let api = Gpapi::from_device_properties_file("default", &email, "/path/to/device.properties")?;
```

## Docs

Documentation for this crate can be found on [docs.rs](https://docs.rs/gpapi/).

## Todo

This includes some subset, but not all, of the Google Play API library. Some of the functionality is missing, such as browsing and searching for packages.

## Credits

This library was originally created by David Weinstein, and is currently maintained by Bill Budington.

It follows some of the conventions set by Aurora's [gplayapi java library](https://gitlab.com/AuroraOSS/gplayapi/).

License: MIT
