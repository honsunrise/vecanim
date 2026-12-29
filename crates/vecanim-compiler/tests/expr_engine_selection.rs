use vecanim_compiler::{
    JsExprEngine, LottieOptions, compile_lottie, compile_lottie_with_expr_engine, default_expr_engine_factory,
};

const LOTTIE_WITH_EXPR: &str = r#"{
  "v": "5.7.4",
  "fr": 30,
  "ip": 0,
  "op": 30,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ddd": 0,
      "ind": 1,
      "ty": 4,
      "nm": "box",
      "sr": 1,
      "ip": 0,
      "op": 30,
      "st": 0,
      "ks": {
        "o": { "a": 0, "k": 100 },
        "r": { "a": 0, "k": 0, "x": "time * 90" },
        "p": { "a": 0, "k": [50, 50, 0] },
        "a": { "a": 0, "k": [0, 0, 0] },
        "s": { "a": 0, "k": [100, 100, 100] }
      },
      "shapes": [
        {
          "ty": "rc",
          "p": { "a": 0, "k": [0, 0] },
          "s": { "a": 0, "k": [40, 40] },
          "r": { "a": 0, "k": 0 }
        },
        {
          "ty": "fl",
          "c": { "a": 0, "k": [1, 0, 0, 1] },
          "o": { "a": 0, "k": 100 }
        }
      ]
    }
  ]
}"#;

#[test]
fn explicit_none_engine_falls_back_to_static_keyframes() {
    let asset = compile_lottie_with_expr_engine(LOTTIE_WITH_EXPR, LottieOptions::default(), None)
        .expect("compiling without an expression engine should succeed");
    assert!(
        asset.anim.is_none(),
        "without evaluating the rotation expression, the static rect should produce no animation tracks"
    );
}

struct ConstantAngleEngine {
    calls: usize,
}

impl JsExprEngine for ConstantAngleEngine {
    fn reset_budget(&mut self) {}

    fn exec(&mut self, _script: &str) -> Result<(), String> {
        Ok(())
    }

    fn eval_string(&mut self, script: &str) -> Result<String, String> {
        self.calls += 1;
        assert!(script.contains("__va_format_step("));
        let angle = (self.calls as f64) * 10.0;
        Ok(format!(r#"{{"a":false,"n":[{angle}]}}"#))
    }
}

#[test]
fn custom_engine_factory_works_regardless_of_cargo_features() {
    let factory = || -> Result<Box<dyn JsExprEngine>, _> { Ok(Box::new(ConstantAngleEngine { calls: 0 })) };
    let asset = compile_lottie_with_expr_engine(LOTTIE_WITH_EXPR, LottieOptions::default(), Some(&factory))
        .expect("custom JsExprEngineFactory should compile Lottie expressions");
    assert!(
        asset.anim.is_some(),
        "custom JsExprEngine should produce animated tracks from evaluated samples"
    );
}

#[test]
fn default_feature_selection_matches_enabled_backends() {
    let has_builtin = cfg!(any(
        feature = "expr-rquickjs",
        feature = "expr-quickjs-jit",
        feature = "expr-boa"
    ));
    assert_eq!(default_expr_engine_factory().is_some(), has_builtin);

    let asset = compile_lottie(LOTTIE_WITH_EXPR, LottieOptions::default())
        .expect("compile_lottie should succeed under every feature combination");
    assert_eq!(asset.anim.is_some(), has_builtin);
}
