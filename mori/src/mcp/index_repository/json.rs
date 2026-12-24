//! JSON objects that keep the order of their members.

use serde::{Serialize, Serializer};
use serde_json::Value;
use serde_json::value::RawValue;

pub(super) enum Json<'a> {
    Value(Value),
    /// A value as the caller spelled it.
    Raw(&'a RawValue),
    List(Vec<Object<'a>>),
    Object(Object<'a>),
}

impl<T: Into<Value>> From<T> for Json<'_> {
    fn from(value: T) -> Self {
        Self::Value(value.into())
    }
}

impl<'a> From<Object<'a>> for Json<'a> {
    fn from(value: Object<'a>) -> Self {
        Self::Object(value)
    }
}

impl Serialize for Json<'_> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Value(value) => value.serialize(out),
            Self::Raw(value) => value.serialize(out),
            Self::List(items) => items.serialize(out),
            Self::Object(object) => object.serialize(out),
        }
    }
}

#[derive(Default)]
pub(super) struct Object<'a>(Vec<(&'a str, Json<'a>)>);

impl<'a> Object<'a> {
    pub(super) fn put(&mut self, key: &'a str, value: impl Into<Json<'a>>) {
        self.0.push((key, value.into()));
    }

    pub(super) fn with(
        mut self,
        key: &'a str,
        value: impl Into<Json<'a>>,
    ) -> Self {
        self.put(key, value);
        self
    }
}

impl Serialize for Object<'_> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}
