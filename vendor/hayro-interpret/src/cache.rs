use crate::util::hash128;
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Null, ObjRef, Object, Stream};
use hayro_syntax::page::Resources;
use kurbo::{Affine, Rect};
use rustc_hash::FxHashMap;
use std::any::Any;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

type CacheMap = FxHashMap<u128, Option<Box<dyn Any + Send + Sync>>>;
#[derive(Clone)]
pub(crate) struct Cache(Arc<Mutex<CacheMap>>);

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(FxHashMap::default())))
    }

    pub(crate) fn get_or_insert_with<T: Clone + Send + Sync + 'static>(
        &self,
        id: u128,
        f: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let mut locked = self.0.lock().unwrap();

        // `get_or_insert_with` would deadlock if the closure accesses the cache.
        match locked.entry(id) {
            Entry::Occupied(o) => o
                .get()
                .as_ref()
                .and_then(|val| val.downcast_ref::<T>().cloned()),
            Entry::Vacant(_) => {
                drop(locked);
                let val = f();
                self.0.lock().unwrap().insert(
                    id,
                    val.clone()
                        .map(|val| Box::new(val) as Box<dyn Any + Send + Sync>),
                );

                val
            }
        }
    }
}

/// The decoded data of a stream, either borrowed from the file or shared from a
/// [`DecodedStreamCache`].
pub(crate) enum DecodedData<'a> {
    Borrowed(&'a [u8]),
    Shared(Arc<[u8]>),
}

impl AsRef<[u8]> for DecodedData<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Borrowed(b) => b,
            Self::Shared(s) => s,
        }
    }
}

/// Decoded streams that are drawn many times, such as Type3 glyph procedures (`CharProcs`), which
/// are otherwise inflated again for every glyph drawn.
///
/// Keyed by [`Stream::cache_key`], so, like [`Cache`], it is only valid within one document.
/// Only data that decoding had to allocate is kept: unfiltered streams are borrowed from the file
/// anyway. A stream larger than [`Self::MAX_ENTRY`], or one that would take the total past
/// [`Self::MAX_TOTAL`], is decoded every time, as without the cache. Failures are remembered.
#[derive(Clone, Default)]
pub(crate) struct DecodedStreamCache(Arc<Mutex<DecodedStreams>>);

#[derive(Default)]
struct DecodedStreams {
    map: FxHashMap<u128, Option<Arc<[u8]>>>,
    bytes: usize,
}

impl DecodedStreamCache {
    const MAX_ENTRY: usize = 1 << 20;
    const MAX_TOTAL: usize = 32 << 20;

    pub(crate) fn get_or_decode<'a>(&self, stream: &Stream<'a>) -> Option<DecodedData<'a>> {
        let key = stream.cache_key();
        if let Some(hit) = self.0.lock().unwrap().map.get(&key) {
            return hit.clone().map(DecodedData::Shared);
        }

        // Decode without holding the lock.
        let decoded = match stream.decoded_data() {
            Ok(std::borrow::Cow::Borrowed(b)) => return Some(DecodedData::Borrowed(b)),
            Ok(std::borrow::Cow::Owned(v)) => Some(Arc::<[u8]>::from(v)),
            Err(_) => None,
        };

        let mut locked = self.0.lock().unwrap();
        let len = decoded.as_ref().map_or(0, |d| d.len());
        if len <= Self::MAX_ENTRY
            && locked.bytes + len <= Self::MAX_TOTAL
            && locked.map.insert(key, decoded.clone()).is_none()
        {
            locked.bytes += len;
        }

        decoded.map(DecodedData::Shared)
    }
}

/// A trait for objects that can generate a unique cache key.
pub trait CacheKey {
    /// Returns the cache key for this object.
    fn cache_key(&self) -> u128;
}

impl<T: CacheKey, U: CacheKey> CacheKey for (T, U) {
    fn cache_key(&self) -> u128 {
        hash128(&(self.0.cache_key(), self.1.cache_key()))
    }
}

impl CacheKey for Dict<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.data())
    }
}

impl CacheKey for Stream<'_> {
    fn cache_key(&self) -> u128 {
        match self.dict().obj_id() {
            Some(obj_id) => hash128(&obj_id),
            None => hash128(&(self.dict().data(), self.raw_data().as_ref())),
        }
    }
}

impl CacheKey for Resources<'_> {
    fn cache_key(&self) -> u128 {
        hash128(
            &[
                &self.ext_g_states,
                &self.fonts,
                &self.properties,
                &self.color_spaces,
                &self.x_objects,
                &self.patterns,
                &self.shadings,
            ]
            .map(Dict::cache_key),
        )
    }
}

impl CacheKey for Null {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for bool {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for hayro_syntax::object::Number {
    fn cache_key(&self) -> u128 {
        hash128(&self.as_f64().to_bits())
    }
}

impl CacheKey for hayro_syntax::object::String<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.as_ref())
    }
}

impl CacheKey for Name<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for Array<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.data())
    }
}

impl CacheKey for Object<'_> {
    fn cache_key(&self) -> u128 {
        match self {
            Object::Null(n) => n.cache_key(),
            Object::Boolean(b) => b.cache_key(),
            Object::Number(n) => n.cache_key(),
            Object::String(s) => s.cache_key(),
            Object::Name(n) => n.cache_key(),
            Object::Dict(d) => d.cache_key(),
            Object::Array(a) => a.cache_key(),
            Object::Stream(s) => s.cache_key(),
        }
    }
}

impl CacheKey for ObjRef {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl<T: CacheKey> CacheKey for MaybeRef<T> {
    fn cache_key(&self) -> u128 {
        match self {
            Self::Ref(r) => r.cache_key(),
            Self::NotRef(o) => o.cache_key(),
        }
    }
}

impl CacheKey for Affine {
    fn cache_key(&self) -> u128 {
        let c = self.as_coeffs();
        hash128(&[
            c[0].to_bits(),
            c[1].to_bits(),
            c[2].to_bits(),
            c[3].to_bits(),
            c[4].to_bits(),
            c[5].to_bits(),
        ])
    }
}

impl CacheKey for Rect {
    fn cache_key(&self) -> u128 {
        hash128(&[
            self.x0.to_bits(),
            self.y0.to_bits(),
            self.x1.to_bits(),
            self.y1.to_bits(),
        ])
    }
}

impl CacheKey for u128 {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}
