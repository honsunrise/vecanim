use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use vecanim_compiler::{
    CompileOptions, LottieOptions, RigCompileOptions, compile_inochi2d_inp, compile_lottie, compile_svg,
};
use vecanim_ir::{
    BlockCompression, CodecConfig, CompiledAsset, DEFAULT_GOP_SIZE, IrTextureFormat, PathCodec,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputFormat {
    Auto,
    Svg,
    Lottie,
    Inp,
    Va,
}

struct CliArgs {
    input: PathBuf,
    output: PathBuf,
    format: InputFormat,
    codec: Option<CodecConfig>,
    gop_size: u8,
    c_header: bool,
    c_symbol: Option<String>,
    no_derivatives: bool,
    lottie_loops: bool,
    max_texture_dim: Option<u16>,
    texture_format: IrTextureFormat,
}

fn print_usage() {
    eprintln!(
        "\
vecanimc {ver} — Ahead-of-time asset compiler for vecanim (SVG / Lottie / Inochi2D -> VA01 / C header)

USAGE:
    vecanimc <INPUT> -o <OUTPUT> [OPTIONS]

INPUT FORMATS:
    .svg              SVG 1.1 / 2 + CSS @keyframes + SMIL animation
    .json             Lottie / Bodymovin JSON (including AOT JS expressions)
    .inp / .inx       Inochi2D 2D rigged character puppet
    .va               Existing VA01 asset (re-encode with target codec or emit C header)

OPTIONS:
    -o, --output <PATH>           Output .va binary or .h C header path
    -f, --format <FMT>            auto (default) | svg | lottie | inp | va
    -c, --codec <CODEC>           raw | qpath-intra | gop-1hop | gop-chain | gop-1hop-lz4 | gop-chain-lz4
        --gop <N>                 GOP keyframe interval 1..={max_gop} for GOP codecs (default: {gop})
        --c-header                Emit a C99 header (`static const uint8_t[]`) instead of raw binary
        --symbol <IDENT>          C identifier name for `--c-header` (default: derived from file stem)
        --max-texture-dim <PX>    Downsample rig textures above PX (e.g. 256 or 96 for MCUs)
        --texture-format <FMT>    rgba8888 (default) | rgb565a8 | indexed8
        --no-loop                 Disable default infinite looping for Lottie inputs
        --no-derivatives          Preserve verbatim SVG under *-ND-* license rules
    -V, --version                 Print version and exit
    -h, --help                    Print this help message",
        ver = env!("CARGO_PKG_VERSION"),
        gop = DEFAULT_GOP_SIZE,
        max_gop = vecanim_ir::MAX_GOP_SIZE,
    );
}

fn parse_codec(s: &str) -> Result<CodecConfig, String> {
    match s {
        "raw" | "raw-f32" => Ok(CodecConfig::RAW),
        "qpath-intra" => Ok(CodecConfig::QPATH_INTRA),
        "gop-1hop" => Ok(CodecConfig::QPATH_GOP_1HOP),
        "gop-chain" => Ok(CodecConfig::QPATH_GOP_CHAIN),
        "gop-1hop-lz4" => Ok(CodecConfig::QPATH_GOP_1HOP_LZ4),
        "gop-chain-lz4" => Ok(CodecConfig::QPATH_GOP_CHAIN_LZ4),
        "raw-lz4" => Ok(CodecConfig {
            path_codec: PathCodec::RawF32,
            block: BlockCompression::Lz4,
            quant_shift: 0,
        }),
        other => Err(format!("unknown codec '{other}'")),
    }
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = env::args().skip(1);
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut format = InputFormat::Auto;
    let mut codec: Option<CodecConfig> = None;
    let mut gop_size = DEFAULT_GOP_SIZE;
    let mut c_header = false;
    let mut c_symbol: Option<String> = None;
    let mut no_derivatives = false;
    let mut lottie_loops = true;
    let mut max_texture_dim: Option<u16> = None;
    let mut texture_format = IrTextureFormat::Rgba8888;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            },
            "-V" | "--version" => {
                println!("vecanimc {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            },
            "-o" | "--output" => {
                let val = args.next().ok_or("missing path after -o/--output")?;
                output = Some(PathBuf::from(val));
            },
            "-f" | "--format" => {
                let val = args.next().ok_or("missing value after -f/--format")?;
                format = match val.as_str() {
                    "auto" => InputFormat::Auto,
                    "svg" => InputFormat::Svg,
                    "lottie" | "json" => InputFormat::Lottie,
                    "inp" | "inx" | "inochi2d" => InputFormat::Inp,
                    "va" | "va01" => InputFormat::Va,
                    other => return Err(format!("unknown input format '{other}'")),
                };
            },
            "-c" | "--codec" => {
                let val = args.next().ok_or("missing value after -c/--codec")?;
                codec = Some(parse_codec(&val)?);
            },
            "--gop" => {
                let val = args.next().ok_or("missing integer after --gop")?;
                let parsed = val.parse::<u8>().map_err(|_| {
                    format!("invalid --gop '{val}' (expected 1..={max})", max = vecanim_ir::MAX_GOP_SIZE)
                })?;
                if parsed == 0 || parsed > vecanim_ir::MAX_GOP_SIZE {
                    return Err(format!(
                        "invalid --gop '{parsed}' (expected 1..={max})",
                        max = vecanim_ir::MAX_GOP_SIZE
                    ));
                }
                gop_size = parsed;
            },
            "--c-header" => {
                c_header = true;
            },
            "--symbol" => {
                let val = args.next().ok_or("missing identifier after --symbol")?;
                validate_c_identifier(&val)?;
                c_symbol = Some(val);
            },
            "--max-texture-dim" => {
                let val = args.next().ok_or("missing pixel size after --max-texture-dim")?;
                let px = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --max-texture-dim '{val}'"))?;
                if px == 0 {
                    return Err("--max-texture-dim must be > 0".to_string());
                }
                max_texture_dim = Some(px);
            },
            "--texture-format" => {
                let val = args.next().ok_or("missing format after --texture-format")?;
                texture_format = match val.as_str() {
                    "rgba8888" => IrTextureFormat::Rgba8888,
                    "rgb565a8" => IrTextureFormat::Rgb565A8,
                    "indexed8" => IrTextureFormat::Indexed8Rgba,
                    other => return Err(format!("unknown --texture-format '{other}'")),
                };
            },
            "--no-loop" => {
                lottie_loops = false;
            },
            "--no-derivatives" => {
                no_derivatives = true;
            },
            s if s.starts_with('-') => {
                return Err(format!("unrecognized option '{s}'"));
            },
            s => {
                if input.is_some() {
                    return Err(format!("unexpected extra positional argument '{s}'"));
                }
                input = Some(PathBuf::from(s));
            },
        }
    }

    let input = input.ok_or("missing <INPUT> file (run `vecanimc --help` for usage)")?;
    let output = output.ok_or("missing -o/--output path (run `vecanimc --help` for usage)")?;
    if !c_header
        && output
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("h") || e.eq_ignore_ascii_case("hpp"))
    {
        c_header = true;
    }

    Ok(Some(CliArgs {
        input,
        output,
        format,
        codec,
        gop_size,
        c_header,
        c_symbol,
        no_derivatives,
        lottie_loops,
        max_texture_dim,
        texture_format,
    }))
}

fn detect_format(path: &Path, bytes: &[u8]) -> Result<InputFormat, String> {
    if CompiledAsset::is_va01(bytes) {
        return Ok(InputFormat::Va);
    }
    if bytes.starts_with(b"TRNSRTS\0") {
        return Ok(InputFormat::Inp);
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("svg") => Ok(InputFormat::Svg),
        Some("json") => Ok(InputFormat::Lottie),
        Some("inp" | "inx") => Ok(InputFormat::Inp),
        Some("va") => Ok(InputFormat::Va),
        _ => {
            let trimmed = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
            match trimmed {
                Some(b'<') => Ok(InputFormat::Svg),
                Some(b'{') => Ok(InputFormat::Lottie),
                _ => Err(format!(
                    "cannot auto-detect input format for '{}'; pass --format svg|lottie|inp|va",
                    path.display()
                )),
            }
        },
    }
}

fn validate_c_identifier(ident: &str) -> Result<(), String> {
    if ident.is_empty() {
        return Err("--symbol cannot be empty".to_string());
    }
    let bytes = ident.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return Err(format!("invalid --symbol '{ident}' (must match [A-Za-z_][A-Za-z0-9_]*)"));
    }
    if !bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return Err(format!("invalid --symbol '{ident}' (must match [A-Za-z_][A-Za-z0-9_]*)"));
    }
    // Reject identifiers in the C/C++ implementation-reserved namespace (`__foo`, `_Foo`)
    // and identifiers ending in `_LEN` which collide with the generated `<SYMBOL>_LEN` macro.
    if ident.starts_with("__") || (bytes[0] == b'_' && bytes.get(1).is_some_and(u8::is_ascii_uppercase)) {
        return Err(format!(
            "invalid --symbol '{ident}' (leading '__' or '_<UPPER>' is reserved by C/C++)"
        ));
    }
    if ident.ends_with("_LEN") {
        return Err(format!("invalid --symbol '{ident}' (cannot end with '_LEN')"));
    }
    const RESERVED_KEYWORDS: &[&str] = &[
        "NULL",
        "VECANIM_ASSET_ALIGN",
        "_Alignas",
        "_Alignof",
        "_Atomic",
        "_BitInt",
        "_Bool",
        "_Complex",
        "_Decimal128",
        "_Decimal32",
        "_Decimal64",
        "_Generic",
        "_Imaginary",
        "_Noreturn",
        "_Static_assert",
        "_Thread_local",
        "alignas",
        "alignof",
        "and",
        "and_eq",
        "auto",
        "bitand",
        "bitor",
        "bool",
        "break",
        "case",
        "catch",
        "char",
        "char8_t",
        "char16_t",
        "char32_t",
        "class",
        "compl",
        "concept",
        "const",
        "const_cast",
        "consteval",
        "constexpr",
        "constinit",
        "continue",
        "co_await",
        "co_return",
        "co_yield",
        "decltype",
        "default",
        "delete",
        "do",
        "double",
        "dynamic_cast",
        "else",
        "enum",
        "explicit",
        "export",
        "extern",
        "false",
        "float",
        "for",
        "friend",
        "goto",
        "if",
        "inline",
        "int",
        "int8_t",
        "int16_t",
        "int32_t",
        "int64_t",
        "int_fast8_t",
        "int_fast16_t",
        "int_fast32_t",
        "int_fast64_t",
        "int_least8_t",
        "int_least16_t",
        "int_least32_t",
        "int_least64_t",
        "intmax_t",
        "intptr_t",
        "long",
        "max_align_t",
        "mutable",
        "namespace",
        "new",
        "noexcept",
        "not",
        "not_eq",
        "nullptr",
        "nullptr_t",
        "offsetof",
        "operator",
        "or",
        "or_eq",
        "private",
        "protected",
        "ptrdiff_t",
        "public",
        "register",
        "reinterpret_cast",
        "requires",
        "restrict",
        "return",
        "short",
        "signed",
        "size_t",
        "sizeof",
        "static",
        "static_assert",
        "static_cast",
        "struct",
        "switch",
        "template",
        "this",
        "thread_local",
        "throw",
        "true",
        "try",
        "typedef",
        "typeid",
        "typename",
        "typeof",
        "typeof_unqual",
        "uint8_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "uint_fast8_t",
        "uint_fast16_t",
        "uint_fast32_t",
        "uint_fast64_t",
        "uint_least8_t",
        "uint_least16_t",
        "uint_least32_t",
        "uint_least64_t",
        "uintmax_t",
        "uintptr_t",
        "union",
        "unsigned",
        "using",
        "virtual",
        "void",
        "volatile",
        "wchar_t",
        "while",
        "xor",
        "xor_eq",
    ];
    if RESERVED_KEYWORDS.contains(&ident) || is_reserved_header_macro(ident) {
        return Err(format!("invalid --symbol '{ident}' (reserved C/C++ keyword or header macro)"));
    }
    Ok(())
}

fn is_reserved_header_macro(ident: &str) -> bool {
    const EXACT_MACROS: &[&str] = &[
        "INTMAX_C",
        "INTMAX_MAX",
        "INTMAX_MIN",
        "INTMAX_WIDTH",
        "INTPTR_MAX",
        "INTPTR_MIN",
        "INTPTR_WIDTH",
        "PTRDIFF_MAX",
        "PTRDIFF_MIN",
        "PTRDIFF_WIDTH",
        "RSIZE_MAX",
        "SIG_ATOMIC_MAX",
        "SIG_ATOMIC_MIN",
        "SIG_ATOMIC_WIDTH",
        "SIZE_MAX",
        "SIZE_WIDTH",
        "UINTMAX_C",
        "UINTMAX_MAX",
        "UINTMAX_WIDTH",
        "UINTPTR_MAX",
        "UINTPTR_WIDTH",
        "WCHAR_MAX",
        "WCHAR_MIN",
        "WCHAR_WIDTH",
        "WINT_MAX",
        "WINT_MIN",
        "WINT_WIDTH",
        "unreachable",
    ];
    if EXACT_MACROS.contains(&ident) {
        return true;
    }
    let Some(after_prefix) = ident.strip_prefix("UINT").or_else(|| ident.strip_prefix("INT")) else {
        return false;
    };
    let Some(mid) = after_prefix
        .strip_suffix("_MAX")
        .or_else(|| after_prefix.strip_suffix("_MIN"))
        .or_else(|| after_prefix.strip_suffix("_WIDTH"))
        .or_else(|| after_prefix.strip_suffix("_C"))
    else {
        return false;
    };
    let digits = mid
        .strip_prefix("_LEAST")
        .or_else(|| mid.strip_prefix("_FAST"))
        .unwrap_or(mid);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn derive_c_identifier(stem: &str) -> String {
    let mut out = String::new();
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        return "VECANIM_ASSET_VA".to_string();
    }
    if out.as_bytes()[0].is_ascii_digit() {
        out.insert_str(0, "VA_");
    }
    if !out.ends_with("_VA") {
        out.push_str("_VA");
    }
    out
}

fn format_c_header(va_bytes: &[u8], symbol: &str, source_name: &str) -> String {
    let safe_source = source_name.replace(['\r', '\n'], " ").replace("*/", "* /");
    let guard = format!("VECANIM_ASSET_{symbol}_H");
    let mut out = String::with_capacity(va_bytes.len() * 6 + 512);
    let _ = writeln!(
        out,
        "/* Generated by vecanimc from {safe_source} ({len} bytes). */",
        len = va_bytes.len()
    );
    let _ = writeln!(out, "#ifndef {guard}");
    let _ = writeln!(out, "#define {guard}");
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <stddef.h>");
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out);
    let _ = writeln!(out, "#if defined(__GNUC__) || defined(__clang__)");
    let _ = writeln!(out, "#define VECANIM_ASSET_ALIGN __attribute__((aligned(16)))");
    let _ = writeln!(out, "#else");
    let _ = writeln!(out, "#define VECANIM_ASSET_ALIGN");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#define {symbol}_LEN ({len}u)", len = va_bytes.len());
    let _ = writeln!(out);
    let _ = writeln!(out, "static const uint8_t {symbol}[{symbol}_LEN] VECANIM_ASSET_ALIGN = {{");
    for chunk in va_bytes.chunks(12) {
        out.push_str("   ");
        for b in chunk {
            let _ = write!(out, " 0x{b:02x},");
        }
        out.push('\n');
    }
    let _ = writeln!(out, "}};");
    let _ = writeln!(out);
    let _ = writeln!(out, "#undef VECANIM_ASSET_ALIGN");
    let _ = writeln!(out, "#endif /* {guard} */");
    out
}

fn run(cli: CliArgs) -> Result<(), String> {
    let raw = fs::read(&cli.input).map_err(|e| format!("failed to read '{}': {e}", cli.input.display()))?;
    let fmt = match cli.format {
        InputFormat::Auto => detect_format(&cli.input, &raw)?,
        explicit => explicit,
    };

    let va_bytes = match fmt {
        InputFormat::Svg => {
            let text = std::str::from_utf8(&raw).map_err(|e| format!("SVG input is not UTF-8: {e}"))?;
            let asset = compile_svg(
                text,
                CompileOptions {
                    no_derivatives: cli.no_derivatives,
                    prefer_vector: true,
                },
            )
            .map_err(|e| e.to_string())?;
            let codec = cli.codec.unwrap_or(CodecConfig::RAW);
            asset.encode_with_codec(codec, cli.gop_size)
        },
        InputFormat::Lottie => {
            let text =
                std::str::from_utf8(&raw).map_err(|e| format!("Lottie JSON input is not UTF-8: {e}"))?;
            let asset = compile_lottie(
                text,
                LottieOptions {
                    loops: cli.lottie_loops,
                    static_pose_secs: None,
                },
            )
            .map_err(|e| e.to_string())?;
            let codec = cli.codec.unwrap_or(CodecConfig::RAW);
            asset.encode_with_codec(codec, cli.gop_size)
        },
        InputFormat::Inp => {
            let lz4 = cli
                .codec
                .map(|c| c.block == BlockCompression::Lz4)
                .unwrap_or(true);
            let asset = compile_inochi2d_inp(
                &raw,
                RigCompileOptions {
                    max_texture_dim: cli.max_texture_dim,
                    texture_format: cli.texture_format,
                    lz4_compress: lz4,
                    ..RigCompileOptions::default()
                },
            )
            .map_err(|e| e.to_string())?;
            let default_codec = if lz4 {
                CodecConfig {
                    path_codec: PathCodec::RawF32,
                    block: BlockCompression::Lz4,
                    quant_shift: 0,
                }
            } else {
                CodecConfig::RAW
            };
            let codec = cli.codec.unwrap_or(default_codec);
            asset.encode_with_codec(codec, cli.gop_size)
        },
        InputFormat::Va => {
            let asset = CompiledAsset::decode(&raw).map_err(|e| format!("invalid VA01: {e}"))?;
            if let Some(codec) = cli.codec {
                asset.encode_with_codec(codec, cli.gop_size)
            } else {
                raw
            }
        },
        InputFormat::Auto => unreachable!(),
    };

    if let Some(parent) = cli.output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }

    if cli.c_header {
        let symbol = match cli.c_symbol {
            Some(s) => s,
            None => {
                let stem = cli
                    .output
                    .file_stem()
                    .or_else(|| cli.input.file_stem())
                    .and_then(|s| s.to_str())
                    .unwrap_or("asset");
                derive_c_identifier(stem)
            },
        };
        let src_name = cli.input.file_name().and_then(|s| s.to_str()).unwrap_or("input");
        let header = format_c_header(&va_bytes, &symbol, src_name);
        fs::write(&cli.output, header)
            .map_err(|e| format!("failed to write '{}': {e}", cli.output.display()))?;
    } else {
        fs::write(&cli.output, &va_bytes)
            .map_err(|e| format!("failed to write '{}': {e}", cli.output.display()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match parse_args() {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(cli)) => match run(cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("vecanimc: error: {err}");
                ExitCode::FAILURE
            },
        },
        Err(err) => {
            eprintln!("vecanimc: error: {err}");
            ExitCode::from(2)
        },
    }
}
