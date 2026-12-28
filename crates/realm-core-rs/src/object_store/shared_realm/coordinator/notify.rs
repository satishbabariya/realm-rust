//! The coordinator's notifier machinery: registering `CollectionNotifier`s,
//! running them on the notifier transaction (`run_async_notifiers`),
//! packaging their results for a `Realm` and the transaction advances that
//! deliver them.

use super::*;
use crate::object_store::collection_change_builder::{builder_copy_construct, ccs_destroy};
use crate::object_store::transact_log_handler::{
    tci_destroy, tci_init, CCI_BUILDER, CCI_BYTES, CCI_OBJ, CCI_STABLE_PATH, CCI_TABLE, TCI_BYTES,
};
use crate::object_store::collection_change_builder::ccb_merge;
use crate::object_store::collection_notifier::{
    collection_notifier_add_required_change_info as cn_add_required_change_info,
    collection_notifier_after_advance as cn_after_advance,
    collection_notifier_attach_to as cn_attach_to, collection_notifier_is_alive as cn_is_alive,
    collection_notifier_is_for_realm as cn_is_for_realm,
    collection_notifier_package_for_delivery as cn_package_for_delivery,
    collection_notifier_prepare_handover as cn_prepare_handover,
    collection_notifier_set_initial_transaction as cn_set_initial_transaction,
    notifier_package_ctor_c1 as np_ctor_coordinator, notifier_package_ctor_tr_c1 as np_ctor_tr,
};
use crate::object_store::transact_log_handler::{
    advance_notifying as transaction_advance_np, advance_observed as transaction_advance_info,
    begin as transaction_begin_np, parse as transaction_parse,
};
use crate::transaction::duplicate as transaction_duplicate;
use crate::object_store::collection_notifier::collection_notifier_version as cn_version;
use crate::transaction::commit_and_continue_as_read as transaction_commit_and_continue_as_read;

/// `NotifierPackage`: `m_pin_tr` (0), `m_notifiers` (0x10), `m_coordinator` (0x28).
const NP_SIZE: usize = 0x30;
const NP_NOTIFIERS: usize = 0x10;
/// `sizeof(CollectionChangeBuilder)`
const BUILDER_SIZE: usize = 0xf0;

/// # Safety
///
/// `n` points to a live `CollectionNotifier`.
#[inline]
unsafe fn has_run(n: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(n, CN_HAS_RUN) != 0
    }
}
/// # Safety
///
/// `n` points to a live `CollectionNotifier`.
#[inline]
unsafe fn have_callbacks(n: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*(n.add(CN_HAVE_CALLBACKS) as *const core::sync::atomic::AtomicU8)).load(core::sync::atomic::Ordering::SeqCst) != 0
    }
}
/// # Safety
///
/// `realm` points to a live `Realm`.
#[inline]
unsafe fn binding(realm: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(realm, R_BINDING)
    }
}

/// A `NotifierPackage` temporary, destroyed on scope exit.
struct Package([u64; NP_SIZE / 8]);
impl Package {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// `NotifierPackage()`
    fn empty() -> Self {
        Package([0; NP_SIZE / 8])
    }
}
impl Drop for Package {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            let p = self.ptr();
            spvec_destroy(p.add(NP_NOTIFIERS));
            let cb: *mut u8 = rd(p, 8);
            if !cb.is_null() {
                sp_release(cb);
            }
        }
    }
}

/// `NotifierPackage(std::move(notifiers), pin_tr)`: the by-value arguments
/// are built (the `shared_ptr` copy first), passed, then destroyed.
///
/// # Safety
///
/// `notifiers` holds valid `shared_ptr<CollectionNotifier>`s; `pin` is a live `shared_ptr<Transaction>` (not owned).
unsafe fn package_with_tr(notifiers: &mut SpVec, pin: Sp) -> Package {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut np = Package([0; NP_SIZE / 8]);
        let pin_copy = owned(sp_copy((&raw const pin).cast()));
        let mut vec = SpVec(core::mem::replace(&mut notifiers.0, [null_mut(); 3]));
        np_ctor_tr(np.ptr(), vec.ptr(), (&raw const pin_copy.0).cast());
        drop(vec);
        drop(pin_copy);
        np
    }
}

/// `static void register_notifier(std::shared_ptr<CollectionNotifier> notifier)`
///
/// # Safety
///
/// `notifier` points to a live `shared_ptr<CollectionNotifier>` whose realm is live and has a coordinator; it is moved from.
#[export_name = "_ZN5realm5_impl16RealmCoordinator17register_notifierESt10shared_ptrINS0_18CollectionNotifierEE"]
pub unsafe extern "C-unwind" fn register_notifier(notifier: *mut Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (*notifier)[0];
        let realm: *mut u8 = rd(n, CN_REALM);
        let this: *mut u8 = rd(realm, R_COORD);
        let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
        cn_set_initial_transaction(n, this.add(CO_NEW_NOTIFIERS));
        spvec_push(this.add(CO_NEW_NOTIFIERS), sp_take(notifier.cast()));
    }
}

/// The `swap_remove` lambda: dead notifiers are released and replaced by
/// the last element.
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<CollectionNotifier>>`.
unsafe fn swap_remove(v: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut did_remove = false;
        let mut i = 0usize;
        while i < vlen(v, 16) {
            let n = sp_at(v, i);
            if cn_is_alive(n) {
                i += 1;
                continue;
            }
            vcall0(n, CN_RELEASE_DATA);
            let size = vlen(v, 16);
            let start: *mut u8 = rd(v, 0);
            if size > i + 1 {
                // container[i] = std::move(container.back())
                let back = start.add((size - 1) * 16);
                let value = sp_take(back);
                sp_assign(start.add(i * 16), value);
            }
            // pop_back()
            let last = start.add((vlen(v, 16) - 1) * 16);
            wr(v, 8, last);
            let cb: *mut u8 = rd(last, 8);
            if !cb.is_null() {
                sp_release(cb);
            }
            did_remove = true;
            // --i, then ++i
        }
        did_remove
    }
}

/// `void clean_up_dead_notifiers()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator23clean_up_dead_notifiersEv"]
pub unsafe extern "C-unwind" fn clean_up_dead_notifiers(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if swap_remove(this.add(CO_NOTIFIERS)) && vlen(this.add(CO_NOTIFIERS), 16) == 0 {
            sp_reset(this.add(CO_NOTIFIER_TR));
            sp_reset(this.add(CO_HANDOVER_TR));
            sp_reset(this.add(CO_SKIP_VERSION));
        }
        swap_remove(this.add(CO_NEW_NOTIFIERS));
    }
}

/// `void on_change()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator9on_changeEv"]
pub unsafe extern "C-unwind" fn on_change(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        {
            let _lock = UniqueLock::new(this.add(CO_RUNNING_MUTEX));
            run_async_notifiers(this);
        }
        let _lock = Guard::new(this.add(CO_REALM_MUTEX));
        let v = this.add(CO_WRN);
        let mut i = 0;
        while i < vlen(v, WRN_SIZE) {
            wrn_notify(rd::<*mut u8>(v, 0).add(i * WRN_SIZE));
            i += 1;
        }
    }
}

/// Destroys a `LocalInfo` built in place, on scope exit or unwinding.
struct DropInfo(*mut LocalInfo);
impl Drop for DropInfo {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { core::ptr::drop_in_place(self.0) }
    }
}

/// A `TransactionChangeInfo` local.
struct LocalInfo([u64; TCI_BYTES / 8]);
impl LocalInfo {
    /// # Safety
    ///
    /// Nothing else uses `this` until this returns; it holds a `TransactionChangeInfo` after.
    unsafe fn new(this: &mut core::mem::MaybeUninit<LocalInfo>) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = this.as_mut_ptr().cast::<u8>();
            tci_init(p);
            p
        }
    }
}
impl Drop for LocalInfo {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { tci_destroy(self.0.as_mut_ptr().cast()) }
    }
}

/// `std::vector<TransactionChangeInfo>` local (filled only up to its reserved
/// capacity: the elements point into themselves and are never relocated).
struct InfoVec(Vec3);
impl Drop for InfoVec {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            let mut p = self.0[0];
            while p != self.0[1] {
                tci_destroy(p);
                p = p.add(TCI_BYTES);
            }
            if !self.0[0].is_null() {
                operator_delete(self.0[0], self.0[2] as usize - self.0[0] as usize);
            }
        }
    }
}

/// `std::tie(c.table_key, c.path, c.obj_key)` equality.
///
/// # Safety
///
/// `a` and `b` point to live `CollectionChangeInfo`s.
unsafe fn same_collection(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<u32>(a, CCI_TABLE) != rd::<u32>(b, CCI_TABLE) {
            return false;
        }
        let pa: Vec3 = rd(a, CCI_STABLE_PATH);
        let pb: Vec3 = rd(b, CCI_STABLE_PATH);
        let n = pa[1] as usize - pa[0] as usize;
        if n != pb[1] as usize - pb[0] as usize {
            return false;
        }
        for i in 0..n / 8 {
            // StableIndex::operator==: by column index for a column, else by salt
            let x = pa[0].add(i * 8);
            let y = pb[0].add(i * 8);
            let eq = if rd::<u8>(x, 0) != 0 { rd::<i16>(x, 2) == rd::<i16>(y, 2) } else { rd::<i32>(x, 4) == rd::<i32>(y, 4) };
            if !eq {
                return false;
            }
        }
        rd::<i64>(a, CCI_OBJ) == rd::<i64>(b, CCI_OBJ)
    }
}

/// `vector<shared_ptr<T>> = other` into an empty vector (exact allocation).
///
/// # Safety
///
/// `dst` is empty; `src` points to a valid `std::vector<shared_ptr<T>>`.
unsafe fn spvec_assign_copy(dst: &mut SpVec, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = vlen(src, 16);
        if n == 0 {
            return;
        }
        let p = operator_new(n * 16);
        for i in 0..n {
            wr(p.add(i * 16), 0, sp_copy(rd::<*mut u8>(src, 0).add(i * 16)));
        }
        dst.0 = [p, p.add(n * 16), p.add(n * 16)];
    }
}

/// `m_notifiers.insert(m_notifiers.end(), first, last)` (copies).
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`; `src` holds valid ones.
unsafe fn spvec_append_copies(v: *mut u8, src: &SpVec) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (src.0[1] as usize - src.0[0] as usize) / 16;
        if n == 0 {
            return;
        }
        let r: Vec3 = rd(v, 0);
        let avail = (r[2] as usize - r[1] as usize) / 16;
        if avail >= n {
            for i in 0..n {
                wr(r[1].add(i * 16), 0, sp_copy(src.0[0].add(i * 16)));
            }
            wr(v, 8, r[1].add(n * 16));
            return;
        }
        let size = vlen(v, 16);
        let max = isize::MAX as usize / 16;
        if max - size < n {
            throw_length_error(c"vector::_M_range_insert".as_ptr().cast());
        }
        let mut len = size + size.max(n);
        if len < size || len > max {
            len = max;
        }
        let new_start = if len != 0 { operator_new(len * 16) } else { null_mut() };
        if size > 0 {
            core::ptr::copy_nonoverlapping(r[0], new_start, size * 16);
        }
        for i in 0..n {
            wr(new_start.add((size + i) * 16), 0, sp_copy(src.0[0].add(i * 16)));
        }
        if !r[0].is_null() {
            operator_delete(r[0], r[2] as usize - r[0] as usize);
        }
        wr(v, 0, [new_start, new_start.add((size + n) * 16), new_start.add(len * 16)]);
    }
}

/// `void run_async_notifiers()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator19run_async_notifiersEv"]
pub unsafe extern "C-unwind" fn run_async_notifiers(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut lock = UniqueLock::new(this.add(CO_NOTIFIER_MUTEX));
        clean_up_dead_notifiers(this);

        if vlen(this.add(CO_NOTIFIERS), 16) == 0 && vlen(this.add(CO_NEW_NOTIFIERS), 16) == 0 {
            return;
        }

        if rd::<*mut u8>(this, CO_NOTIFIER_TR).is_null() {
            let mut r: Sp = [null_mut(); 2];
            db_start_read((&raw mut r).cast(), database(this), VersionId::LATEST);
            sp_assign(this.add(CO_NOTIFIER_TR), r);
        }

        let newest = database(this).start_read(VersionId::LATEST).into_shared_ptr();
        let version = tr_version_id(newest.get());

        let skip_version = owned(sp_take(this.add(CO_SKIP_VERSION)));

        let mut notifiers = SpVec::new();
        if version.version != tr_version(rd::<*mut u8>(this, CO_NOTIFIER_TR)) {
            spvec_assign_copy(&mut notifiers, this.add(CO_NOTIFIERS));
        } else if vlen(this.add(CO_NEW_NOTIFIERS), 16) == 0 {
            return;
        }

        let new_notifiers = SpVec(rd(this, CO_NEW_NOTIFIERS));
        wr(this, CO_NEW_NOTIFIERS, [null_mut::<u8>(); 3]);
        spvec_append_copies(this.add(CO_NOTIFIERS), &new_notifiers);
        lock.unlock();

        let mut new_notifier_change_info = InfoVec([null_mut(); 3]);
        if !new_notifiers.is_empty() {
            let n = (new_notifiers.0[1] as usize - new_notifiers.0[0] as usize) / 16;
            if n > isize::MAX as usize / TCI_BYTES {
                throw_length_error(c"vector::reserve".as_ptr().cast());
            }
            let p = operator_new(n * TCI_BYTES);
            new_notifier_change_info.0 = [p, p, p.add(n * TCI_BYTES)];
            for notifier in new_notifiers.items() {
                if cn_version(notifier).version == version.version {
                    continue;
                }
                let back = new_notifier_change_info.0[1];
                tci_init(back);
                new_notifier_change_info.0[1] = back.add(TCI_BYTES);
                cn_add_required_change_info(notifier, back);
                transaction_parse(newest.get(), back, cn_version(notifier).version, version.version);
            }
        }

        if !skip_version.get().is_null() && tr_version(skip_version.get()) != version.version {
            let mut info = core::mem::MaybeUninit::<LocalInfo>::uninit();
            let ip = LocalInfo::new(&mut info);
            let info = info.assume_init_mut();
            let _info_guard = DropInfo(info);
            for notifier in notifiers.items() {
                cn_add_required_change_info(notifier, ip);
            }
            let sv = tr_version_id(skip_version.get());
            transaction_advance_info(rd(this, CO_NOTIFIER_TR), ip, sv.version, sv.index);
            for notifier in notifiers.items() {
                vcall0(notifier, CN_RUN);
            }
            {
                let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
                for notifier in notifiers.items() {
                    cn_prepare_handover(notifier);
                }
            }
        }

        let mut change_info = core::mem::MaybeUninit::<LocalInfo>::uninit();
        let cp = LocalInfo::new(&mut change_info);
        let change_info = change_info.assume_init_mut();
        let _change_info_guard = DropInfo(change_info);
        for notifier in notifiers.items() {
            cn_add_required_change_info(notifier, cp);
        }
        transaction_advance_info(rd(this, CO_NOTIFIER_TR), cp, version.version, version.index);

        {
            let collections: Vec3 = rd(cp, 0);
            let count = (collections[1] as usize - collections[0] as usize) / CCI_BYTES;
            let item = |k: usize| collections[0].add(k * CCI_BYTES);
            let mut i = count;
            while i > 0 {
                for j in 0..i - 1 {
                    if same_collection(item(i - 1), item(j)) {
                        let mut tmp = [0u64; BUILDER_SIZE / 8];
                        let t = tmp.as_mut_ptr().cast::<u8>();
                        builder_copy_construct(t, rd(item(j), CCI_BUILDER));
                        struct Tmp(*mut u8);
                        impl Drop for Tmp {
                            fn drop(&mut self) {
                                // SAFETY: the guard is armed only while it owns what it releases.
                                unsafe { ccs_destroy(self.0) }
                            }
                        }
                        let g = Tmp(t);
                        ccb_merge(rd(item(i - 1), CCI_BUILDER), t);
                        drop(g);
                        break;
                    }
                }
                i -= 1;
            }
        }

        for notifier in new_notifiers.items() {
            let mut tr = owned(sp_copy(this.add(CO_NOTIFIER_TR)));
            cn_attach_to(notifier, (&raw mut tr.0).cast());
            drop(tr);
            vcall0(notifier, CN_RUN);
        }
        for notifier in notifiers.items() {
            vcall0(notifier, CN_RUN);
        }

        let _lock2 = Guard::new(this.add(CO_NOTIFIER_MUTEX));
        for notifier in new_notifiers.items() {
            cn_prepare_handover(notifier);
        }
        for notifier in notifiers.items() {
            cn_prepare_handover(notifier);
        }
        clean_up_dead_notifiers(this);
        if vlen(this.add(CO_NOTIFIERS), 16) != 0 {
            let mut r: Sp = [null_mut(); 2];
            db_start_read((&raw mut r).cast(), database(this), VersionId { version: version.version, index: version.index });
            sp_assign(this.add(CO_HANDOVER_TR), r);
        }
        // Locals are destroyed in reverse: the lock, change_info, the change
        // infos of the new notifiers, new_notifiers, notifiers, skip_version,
        // the newest transaction.
        let _ = (&new_notifier_change_info, &skip_version, &newest);
    }
}

/// `void commit_write(Realm& realm, bool commit_to_disk = true)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator12commit_writeERNS_5RealmEb"]
pub unsafe extern "C-unwind" fn commit_write(this: *mut u8, realm: *mut u8, commit_to_disk: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tr = transaction(realm);
        {
            let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
            transaction_commit_and_continue_as_read(crate::transaction::Transaction::from_ptr(tr), commit_to_disk as u8 as u32);
            let v = this.add(CO_NOTIFIERS);
            let mut have_notifiers = false;
            for i in 0..vlen(v, 16) {
                let n = sp_at(v, i);
                if cn_is_for_realm(n, realm) && have_callbacks(n) {
                    have_notifiers = true;
                    break;
                }
            }
            if have_notifiers {
                let mut r: Sp = [null_mut(); 2];
                transaction_duplicate((&raw mut r).cast(), crate::transaction::Transaction::from_ptr(tr));
                sp_assign(this.add(CO_SKIP_VERSION), r);
            }
        }
        let b = binding(realm);
        if !b.is_null() {
            // did_change({}, {}) with two empty vectors
            let mut observers: Vec3 = [null_mut(); 3];
            let mut invalidated: Vec3 = [null_mut(); 3];
            let f: unsafe extern "C-unwind" fn(*mut u8, *const Vec3, *const Vec3, u32) = core::mem::transmute(vslot(b, BC_DID_CHANGE));
            f(b, &observers, &invalidated, 1);
            for v in [&mut invalidated, &mut observers] {
                if !v[0].is_null() {
                    operator_delete(v[0], v[2] as usize - v[0] as usize);
                }
            }
        }
    }
}

/// `std::vector<std::shared_ptr<CollectionNotifier>> notifiers_for_realm(Realm&)`
///
/// # Safety
///
/// `ret` is storage for a `std::vector<shared_ptr<CollectionNotifier>>`. `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator19notifiers_for_realmERNS_5RealmE"]
pub unsafe extern "C-unwind" fn notifiers_for_realm(ret: *mut Vec3, this: *mut u8, realm: *mut u8) -> *mut Vec3 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut out = SpVec::new();
        for off in [CO_NEW_NOTIFIERS, CO_NOTIFIERS] {
            let v = this.add(off);
            for i in 0..vlen(v, 16) {
                if cn_is_for_realm(sp_at(v, i), realm) {
                    spvec_push_copy(out.ptr(), rd::<*mut u8>(v, 0).add(i * 16));
                }
            }
        }
        *ret = out.0;
        core::mem::forget(out);
        ret
    }
}

/// `void advance_to_ready(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator16advance_to_readyERNS_5RealmE"]
pub unsafe extern "C-unwind" fn advance_to_ready(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _self = shared_from_this(this);
        let mut tr = SharedPtr::null();
        transaction_ref(&mut tr.0, realm);
        let current_version = tr_version(tr.get());

        let mut notifiers = SpVec::new();
        let mut handover = SharedPtr::null();
        {
            let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
            let v = this.add(CO_NEW_NOTIFIERS);
            for i in 0..vlen(v, 16) {
                if cn_is_for_realm(sp_at(v, i), realm) {
                    return;
                }
            }
            let v = this.add(CO_NOTIFIERS);
            for i in 0..vlen(v, 16) {
                let n = sp_at(v, i);
                if !cn_is_for_realm(n, realm) {
                    continue;
                }
                if !has_run(n) {
                    return;
                }
                if !cn_package_for_delivery(n) {
                    continue;
                }
                spvec_push_copy(notifiers.ptr(), rd::<*mut u8>(v, 0).add(i * 16));
            }
            sp_copy_assign((&raw mut handover.0).cast(), rd(this, CO_HANDOVER_TR));
        }

        if notifiers.is_empty() {
            let mut np = Package::empty();
            transaction_advance_np((&raw const tr.0).cast(), binding(realm), np.ptr());
            return;
        }
        if handover.get().is_null() {
            return;
        }
        let notifier_version = tr_version(handover.get());
        if notifier_version < current_version {
            return;
        }
        if notifier_version == current_version {
            if !binding(realm).is_null() {
                vcall0(binding(realm), BC_WILL_SEND);
            }
            if is_closed(realm) {
                return;
            }
            for n in notifiers.items() {
                cn_after_advance(n);
            }
            if is_closed(realm) {
                return;
            }
            if !binding(realm).is_null() {
                vcall0(binding(realm), BC_DID_SEND);
            }
            return;
        }
        let mut np = package_with_tr(&mut notifiers, handover.0);
        transaction_advance_np((&raw const tr.0).cast(), binding(realm), np.ptr());
    }
}

/// `bool advance_to_latest(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator17advance_to_latestERNS_5RealmE"]
pub unsafe extern "C-unwind" fn advance_to_latest(this: *mut u8, realm: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _self = shared_from_this(this);
        let mut tr = SharedPtr::null();
        transaction_ref(&mut tr.0, realm);

        let mut notifiers = SpVec::new();
        {
            let _lock = UniqueLock::new(this.add(CO_NOTIFIER_MUTEX));
            let mut tmp: Vec3 = [null_mut(); 3];
            notifiers_for_realm(&mut tmp, this, realm);
            let old = core::mem::replace(&mut notifiers.0, tmp);
            drop(SpVec(old));
        }
        let mut pin = SharedPtr::null();
        package_notifiers(&mut pin.0, this, notifiers.ptr(), db_get_version_of_latest_snapshot(database(this)));

        let prev_version = tr_version(tr.get());
        {
            let mut np = package_with_tr(&mut notifiers, pin.0);
            transaction_advance_np((&raw const tr.0).cast(), binding(realm), np.ptr());
        }
        !is_closed(realm) && prev_version != tr_version(tr.get())
    }
}

/// `void promote_to_write(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator16promote_to_writeERNS_5RealmE"]
pub unsafe extern "C-unwind" fn promote_to_write(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _self = shared_from_this(this);
        let mut lock = UniqueLock::new(this.add(CO_NOTIFIER_MUTEX));
        let mut notifiers = SpVec::new();
        notifiers_for_realm(&mut notifiers.0, this, realm);
        lock.unlock();

        let mut np = Package([0; NP_SIZE / 8]);
        {
            let mut vec = SpVec(core::mem::replace(&mut notifiers.0, [null_mut(); 3]));
            np_ctor_coordinator(np.ptr(), vec.ptr(), this);
        }
        let mut tr = SharedPtr::null();
        transaction_ref(&mut tr.0, realm);
        transaction_begin_np((&raw const tr.0).cast(), binding(realm), np.ptr());
        drop(tr);
        drop(np);
    }
}

/// `void process_available_async(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm` of this coordinator.
#[export_name = "_ZN5realm5_impl16RealmCoordinator23process_available_asyncERNS_5RealmE"]
pub unsafe extern "C-unwind" fn process_available_async(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _self = shared_from_this(this);
        let mut current = OptVersionId { version: 0, index: 0, engaged: 0 };
        current_transaction_version(&mut current, realm);
        let mut notifiers = SpVec::new();
        {
            let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
            let handover: *mut u8 = rd(this, CO_HANDOVER_TR);
            if handover.is_null() {
                return;
            }
            if current.engaged as u8 != 0 && current.version != tr_version(handover) {
                return;
            }
            let v = this.add(CO_NOTIFIERS);
            for i in 0..vlen(v, 16) {
                let n = sp_at(v, i);
                if !cn_is_for_realm(n, realm) || !has_run(n) || !cn_package_for_delivery(n) {
                    continue;
                }
                spvec_push_copy(notifiers.ptr(), rd::<*mut u8>(v, 0).add(i * 16));
            }
        }
        if notifiers.is_empty() {
            return;
        }
        if !binding(realm).is_null() {
            vcall0(binding(realm), BC_WILL_SEND);
        }
        if is_closed(realm) {
            return;
        }
        for n in notifiers.items() {
            cn_after_advance(n);
        }
        if is_closed(realm) {
            return;
        }
        if !binding(realm).is_null() {
            vcall0(binding(realm), BC_DID_SEND);
        }
    }
}

/// `TransactionRef package_notifiers(NotifierVector& notifiers, VersionID::version_type target_version)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Transaction>`. `this` points to a live `RealmCoordinator`. `notifiers` points to a valid `std::vector<shared_ptr<CollectionNotifier>>`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator17package_notifiersERSt6vectorISt10shared_ptrINS0_18CollectionNotifierEESaIS5_EEm"]
pub unsafe extern "C-unwind" fn package_notifiers(ret: *mut Sp, this: *mut u8, notifiers: *mut u8, target_version: u64) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ready = || -> bool {
            let _lock = UniqueLock::new(this.add(CO_NOTIFIER_MUTEX));
            let handover: *mut u8 = rd(this, CO_HANDOVER_TR);
            let up_to_date = !handover.is_null() && tr_version(handover) >= target_version;
            for i in 0..vlen(notifiers, 16) {
                let n = sp_at(notifiers, i);
                if !(!have_callbacks(n) || (has_run(n) && up_to_date)) {
                    return false;
                }
            }
            true
        };
        if !ready() {
            let _lock = UniqueLock::new(this.add(CO_RUNNING_MUTEX));
            if !ready() {
                run_async_notifiers(this);
            }
        }

        let _lock = UniqueLock::new(this.add(CO_NOTIFIER_MUTEX));
        let handover: *mut u8 = rd(this, CO_HANDOVER_TR);
        if handover.is_null() || tr_version(handover) < target_version {
            spvec_clear(notifiers);
            *ret = [null_mut(); 2];
            return ret;
        }
        // remove_if(!has_run || !package_for_delivery), then erase
        let pred = |n: *mut u8| !has_run(n) || !cn_package_for_delivery(n);
        let r: Vec3 = rd(notifiers, 0);
        let mut first = r[0];
        while first != r[1] && !pred(rd(first, 0)) {
            first = first.add(16);
        }
        if first != r[1] {
            let mut i = first.add(16);
            while i != r[1] {
                if !pred(rd(i, 0)) {
                    let value = sp_take(i);
                    sp_assign(first, value);
                    first = first.add(16);
                }
                i = i.add(16);
            }
        }
        if first != r[1] {
            let mut p = first;
            while p != r[1] {
                let cb: *mut u8 = rd(p, 8);
                if !cb.is_null() {
                    sp_release(cb);
                }
                p = p.add(16);
            }
            wr(notifiers, 8, first);
        }
        *ret = if vlen(notifiers, 16) == 0 { [null_mut(); 2] } else { sp_copy(this.add(CO_HANDOVER_TR)) };
        ret
    }
}
