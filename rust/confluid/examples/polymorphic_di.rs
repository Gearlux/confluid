//! Standalone runnable example demonstrating polymorphic trait DI (`SharedTrait<dyn Encoder>`),
//! deferred `Partial<T>` construction with runtime injection, and `@axis=$key` target selectors.

use indexmap::IndexMap;

use confluid::{configurable, load, Partial, Shared, SharedTrait, Value};

pub trait Encoder: Send + Sync {
    fn summary(&self) -> String;
}

#[configurable(name = "Backbone", framework = "cnn", implements(Encoder))]
#[derive(Debug)]
pub struct ConvEncoder {
    #[confluid(default = 64)]
    pub channels: i64,
}

impl Encoder for ConvEncoder {
    fn summary(&self) -> String {
        format!("ConvEncoder(channels={})", self.channels)
    }
}

#[configurable(name = "Backbone", framework = "vit", implements(Encoder))]
#[derive(Debug)]
pub struct VitEncoder {
    #[confluid(default = 12)]
    pub heads: i64,
}

impl Encoder for VitEncoder {
    fn summary(&self) -> String {
        format!("VitEncoder(heads={})", self.heads)
    }
}

#[configurable]
#[derive(Debug)]
pub struct Detector {
    pub encoder: SharedTrait<dyn Encoder>,
    pub head_factory: Partial<SharedTrait<dyn Encoder>>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let yaml = r#"
arch: vit
heads: 16
detector: !class:Detector
  encoder: !class:Backbone@framework=$arch
  head_factory: !partial:Backbone@framework=cnn
"#;

    let doc = load(yaml)?;
    let det: Shared<Detector> = doc.get_typed("detector")?;
    let dg = det.read().unwrap();
    assert_eq!(dg.encoder.read().unwrap().summary(), "VitEncoder(heads=16)");

    let mut rt = IndexMap::new();
    rt.insert("channels".to_string(), Value::Int(256));
    let head = dg.head_factory.flow_with(rt)?;
    assert_eq!(head.read().unwrap().summary(), "ConvEncoder(channels=256)");
    Ok(())
}
