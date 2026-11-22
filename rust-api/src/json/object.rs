//! Ordered JSON fields with order-independent equality and indexed lookup.
use super::Value;
use std::collections::BTreeMap;
use std::ops::Deref;

/// Object field order is retained for legacy Python string conversion.
#[derive(Clone, Debug, Default)]
pub struct Object {
    fields: BTreeMap<String, Value>,
    order: Vec<String>,
}

impl Object {
    /// Construct an empty object.
    pub fn new() -> Self {
        Self::default()
    }
    /// Insert a field, preserving the first insertion position when replacing it.
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        if !self.fields.contains_key(&key) {
            self.order.push(key.clone());
        }
        self.fields.insert(key, value)
    }
    /// Remove a field and its insertion position.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let value = self.fields.remove(key);
        if value.is_some() {
            self.order.retain(|existing| existing != key);
        }
        value
    }
    /// Iterate in insertion order, including after a remove and reinsert.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.order.iter().map(|key| (key, &self.fields[key]))
    }
}

impl Deref for Object {
    type Target = BTreeMap<String, Value>;
    fn deref(&self) -> &Self::Target {
        &self.fields
    }
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        self.fields == other.fields
    }
}

impl FromIterator<(String, Value)> for Object {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(iter: T) -> Self {
        let mut object = Self::new();
        for (key, value) in iter {
            object.insert(key, value);
        }
        object
    }
}

impl<const N: usize> From<[(String, Value); N]> for Object {
    fn from(fields: [(String, Value); N]) -> Self {
        fields.into_iter().collect()
    }
}
