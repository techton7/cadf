# cadf

Open CAD file format (`.cadf`) specification types and Rust runtime foundations.

## Status

`0.1.0` is an initial foundation release establishing the `cadf` crate name, repository, and minimal binary header primitives (`MAGIC`, `FormatVersion`, `Header`, `Error`). The full format specification, storage runtime, conformance tooling, and host CAD adapters are under active design.

## Goals

- Open, zero-dependency core format (`MIT OR Apache-2.0`) without proprietary CAD file reverse-engineering dependencies
- Compact, fast binary layout designed for partial loading, incremental saves, spatial indexing, and custom vendor extensions
- First-class embeddable format runtime for native CAD applications alongside a host-agnostic adapter layer for existing CAD software

## Usage

```rust
use cadf::{FormatVersion, Header};

let header = Header::new(FormatVersion::CURRENT, 0);
let encoded = header.to_bytes();
let decoded = Header::from_bytes(&encoded).expect("valid CADF header");

assert_eq!(decoded, header);
```

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
