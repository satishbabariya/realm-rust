//! Vtables, typeinfo and typeinfo names whose next definer after the ported
//! objects is list.o: the nineteen `Lst<T>`, their `_Sp_counted_deleter`
//! control blocks and `default_delete` names, the `make_shared` blocks of
//! `Lst<Mixed>` and `Dictionary`, `CollectionBaseImpl<DictionaryBase>`,
//! `DummyParent` and `BPlusTreeMixed`.
//!
//! `rtti.s` is generated slot for slot from the oracle's list.o relocations:
//! `migration/tools/gen_rtti.py list.cpp.o <symbols>` with the data symbols
//! of the link closure (JOURNAL unit 101).

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));
