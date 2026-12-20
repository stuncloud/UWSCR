use super::Object;

use indexmap::IndexMap;
use strum_macros::{EnumString, VariantNames, EnumProperty};
use num_derive::{ToPrimitive, FromPrimitive};

#[allow(non_camel_case_types)]
#[derive(Debug, EnumString, EnumProperty, VariantNames, ToPrimitive, FromPrimitive)]
pub enum HashTblEnum {
    #[strum(props(desc="キーの大文字小文字を区別"))]
    HASH_CASECARE = 0x1000,
    #[strum(props(desc="キーをソート"))]
    HASH_SORT = 0x2000,
    #[strum(props(desc="キーが存在するかどうか"))]
    HASH_EXISTS = -103,
    #[strum(props(desc="キーを削除"))]
    HASH_REMOVE = -104,
    #[strum(props(desc="キーを取得"))]
    HASH_KEY = -101,
    #[strum(props(desc="値を取得"))]
    HASH_VAL = -102,
    #[strum(props(desc="連想配列をクリア"))]
    HASH_REMOVEALL = -109,
    // HASH_UNKNOWN = 0,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HashTbl {
    map: IndexMap<String, Object>,
    sort: bool,
    casecare: bool,
}

impl HashTbl {
    pub fn new(sort: bool, casecare: bool) -> Self {
        HashTbl {
            map: IndexMap::new(),
            sort,
            casecare
        }
    }

    pub fn map(&self) -> IndexMap<String, Object> {
        self.map.clone()
    }

    pub fn keys(&self) -> Vec<Object> {
        self.map.keys().map(|key| Object::String(key.clone())).collect()
    }
    pub fn values(&self) -> Vec<Object> {
        self.map.values().cloned().collect()
    }
    pub fn iter(&self) -> indexmap::map::Iter<'_, String, Object> {
        self.map.iter()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn insert(&mut self, name: String, value: Object) {
        let key = if ! self.casecare { name.to_ascii_uppercase() } else { name };
        let new = self.map.contains_key(&key);
        self.map.insert(key, value);
        if self.sort && ! new { // sort がtrueでかつ追加した場合はソートする
            self.map.sort_keys();
        }
    }

    pub fn get(&self, name: &String) -> Object {
        let key = if ! self.casecare { name.to_ascii_uppercase() } else { name.to_string() };
        self.map.get(&key).unwrap_or(&Object::Empty).clone()
    }
    // hash[i, hash_key]
    pub fn get_key(&self, index: usize) -> Object {
        self.map.get_index(index).map_or(
            Object::Empty,
            |(s, _)| Object::String(s.clone())
        )
    }
    // hash[i, hash_val]
    pub fn get_value(&self, index: usize) -> Object {
        self.map.get_index(index).map_or(
            Object::Empty,
            |(_, v)| v.clone()
        )
    }
    // hash[key, hash_exists]
    pub fn check(&self, name: String) -> Object {
        let key = if ! self.casecare { name.to_ascii_uppercase() } else { name };
        Object::Bool(self.map.contains_key(&key))

    }
    // hash[key, hash_remove]
    pub fn remove(&mut self, name: String) -> Object {
        let key = if ! self.casecare { name.to_ascii_uppercase() } else { name };
        let removed = self.map.shift_remove(&key).is_some();
        Object::Bool(removed)
    }
    // hash = hash_removeall
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// WebResponse::headerに値を追加する
    pub fn insert_response_header(&mut self, header: impl ToString, value: impl Into<Object>) {
        let key = header.to_string();
        let key = if self.casecare { key } else { key.to_ascii_uppercase() };
        let value = value.into();
        if let Some(obj) = self.map.get_mut(&key) {
            if let Object::Array(arr) = obj {
                arr.push(value);
            } else {
                let arr = vec![obj.clone(), value];
                *obj = Object::Array(arr);
            }
        } else {
            self.map.insert(key, value);
        }
    }
}
