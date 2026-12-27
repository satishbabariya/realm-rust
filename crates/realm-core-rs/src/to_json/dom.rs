//! The nlohmann::json 3.11.2 document that `Obj::set_json` and `bson::parse` parse into
//! (`basic_json<ObjectType, std::vector, std::string, bool, int64_t, uint64_t, double>`).
//!
//! Only the heap can show how it is made: every container is a block from `operator new`
//! with the size of the C++ object (string 32, vector 24, map 48, map node 80, value 16),
//! grows as libstdc++ grows it, and is freed in the order of `json_value::destroy` and of
//! `std::map`'s destructor. That order depends on the shape of the red-black tree.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, replace, size_of};
use core::ptr::drop_in_place;

use crate::cxx::noexcept;
use crate::libstdcxx::{CxxBox, LocalVec, Movable, OwnedString};
use crate::rb_tree::RbTree;

/// `basic_json` with `M` as its `object_t`.
///
/// The variants are in the order of `value_t`. A parser makes no binary values.
#[repr(C, u8)]
pub(crate) enum Json<M: Object> {
    Null,
    Object(CxxBox<M>),
    Array(CxxBox<LocalVec<Json<M>>>),
    String(CxxBox<OwnedString>),
    Boolean(bool),
    Integer(i64),
    Unsigned(u64),
    Float(f64),
    Discarded,
}
const _: () = {
    assert!(size_of::<Json<StdMap>>() == 16);
    assert!(size_of::<LocalVec<Json<StdMap>>>() == 24);
    assert!(size_of::<OwnedString>() == 32);
};

// SAFETY: a value has pointers only to other blocks.
unsafe impl<M: Object> Movable for Json<M> {}

impl<M: Object> Json<M> {
    /// `basic_json(value_t::object)`.
    pub(crate) fn object() -> Self {
        Json::Object(M::create()) // Throws
    }

    /// `basic_json(value_t::array)`.
    pub(crate) fn array() -> Self {
        Json::Array(CxxBox::new(LocalVec::new())) // Throws
    }

    /// `basic_json(const string_t&)`.
    pub(crate) fn string(bytes: &[u8]) -> Self {
        // SAFETY: this constructs the string, which stays in its block.
        Json::String(unsafe { CxxBox::construct(|s| OwnedString::construct(s, bytes)) }) // Throws
    }

    /// `size()`.
    pub(crate) fn size(&self) -> usize {
        match self {
            Json::Null => 0,
            Json::Object(members) => members.len(),
            Json::Array(elements) => elements.len(),
            _ => 1,
        }
    }

    /// Moves the children of a container to `stack` in order. That leaves nulls.
    fn take_children(&mut self, stack: &mut LocalVec<Self>) {
        match self {
            Json::Object(members) => members.take_values(stack), // Throws
            Json::Array(elements) => {
                for element in elements.iter_mut() {
                    stack.push(replace(element, Json::Null)); // Throws
                }
            }
            _ => {}
        }
    }
}

/// `json_value::destroy()`: the descendants of a container are first moved to a local stack,
/// so that a deep document needs no recursion.
impl<M: Object> Drop for Json<M> {
    fn drop(&mut self) {
        if !matches!(self, Json::Object(_) | Json::Array(_)) {
            return;
        }
        noexcept(|| {
            let mut stack = LocalVec::new();
            stack.reserve(self.size());
            self.take_children(&mut stack);
            while let Some(mut value) = stack.pop() {
                value.take_children(&mut stack);
                match &mut value {
                    Json::Object(members) => members.clear(),
                    Json::Array(nulls) => nulls.clear(),
                    _ => {}
                }
            }
        })
    }
}

/// The `object_t` of a `basic_json`: `std::map` here, and the `LinearMap` of bson.cpp.
pub(crate) trait Object: Sized {
    /// `new object_t()`.
    fn create() -> CxxBox<Self>;
    fn len(&self) -> usize;
    /// `operator[](key)`, as `json_sax_dom_parser::key` calls it.
    fn index(&mut self, key: &[u8]) -> &mut Json<Self>;
    /// Moves the values to `stack` in order. That leaves nulls.
    fn take_values(&mut self, stack: &mut LocalVec<Json<Self>>);
    fn clear(&mut self);
}

/// `std::pair<const std::string, basic_json>`. It must stay in place.
#[repr(C)]
pub(crate) struct Member<M: Object> {
    key: OwnedString,
    pub(crate) value: Json<M>,
}
const _: () = {
    assert!(size_of::<Member<StdMap>>() == 48);
    assert!(offset_of!(Member<StdMap>, value) == 32);
};

impl<M: Object> Member<M> {
    /// Copies the key, then makes the value.
    ///
    /// # Safety
    /// `this` must be writable. The member must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, key: &[u8], make: impl FnOnce() -> Json<M>) {
        /// A key without a value yet.
        struct Key(*mut OwnedString);
        impl Drop for Key {
            fn drop(&mut self) {
                // SAFETY: the key is constructed, and nothing uses it after this.
                unsafe { drop_in_place(self.0) }
            }
        }
        // SAFETY: same contract. The key is destroyed only if there is no value.
        unsafe {
            OwnedString::construct(&raw mut (*this).key, key); // Throws
            let key = Key(&raw mut (*this).key);
            (&raw mut (*this).value).write(make()); // Throws
            core::mem::forget(key);
        }
    }

    pub(crate) fn key(&self) -> &[u8] {
        self.key.as_bytes()
    }
}

/// C++ destroys the value before the key.
impl<M: Object> Drop for Member<M> {
    fn drop(&mut self) {
        self.value = Json::Null;
    }
}

/// `std::map<std::string, basic_json, std::less<>>`.
#[repr(transparent)]
pub(crate) struct StdMap(RbTree<Member<StdMap>>);

impl StdMap {
    /// The members in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Member<StdMap>> {
        self.0.iter()
    }
}

impl Object for StdMap {
    fn create() -> CxxBox<Self> {
        // SAFETY: this constructs the map, which stays in its block.
        unsafe { CxxBox::construct(|map: *mut StdMap| RbTree::construct(&raw mut (*map).0)) } // Throws
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn index(&mut self, key: &[u8]) -> &mut Json<Self> {
        // SAFETY: the map is constructed. A node stays in place, and the result borrows the
        // map.
        unsafe {
            let member = RbTree::emplace(
                &mut self.0,
                |member| member.key().cmp(key),
                |member| Member::construct(member, key, || Json::Null),
            ); // Throws
            &mut (*member).value
        }
    }

    fn take_values(&mut self, stack: &mut LocalVec<Json<Self>>) {
        for member in self.0.iter_mut() {
            stack.push(replace(&mut member.value, Json::Null)); // Throws
        }
    }

    fn clear(&mut self) {
        // SAFETY: the map is constructed, and `drop_in_place` destroys a member.
        unsafe { RbTree::clear(&mut self.0, drop_in_place) }
    }
}

impl Drop for StdMap {
    fn drop(&mut self) {
        // SAFETY: as in `clear`. Nothing uses the map after this.
        unsafe { RbTree::destroy(&mut self.0, drop_in_place) }
    }
}
