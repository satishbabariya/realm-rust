#!/usr/bin/env python3
"""Emit the Rust export table for the header-inline query node templates that
query.o instantiates (one wrapper per C++ symbol).

    gen_query_exports.py <needed-symbols.txt> > nmdb/crates/nmdb-core/src/query/exports.rs

<needed-symbols.txt> holds one mangled name per line (an optional leading
size column is ignored): the symbols the hybrid link still takes from query.o.
Each function is mapped from its demangled name to a generic function in
query/node.rs; each class's vtable gets a `Vt` type. Names no rule covers are
listed on stderr.
"""
import re
import subprocess
import sys

syms = []
for line in open(sys.argv[1]):
    parts = line.split()
    if parts:
        syms.append(parts[-1])
dem = subprocess.run(['c++filt'], input='\n'.join(syms), capture_output=True, text=True).stdout.split('\n')
names = dict(zip(syms, dem))

COND = r'realm::(\w+)'
LEAF = {'realm::BasicArray<float>': 'LFloat', 'realm::BasicArray<double>': 'LDouble',
        'realm::ArrayInteger': 'LInt', 'realm::ArrayIntNull': 'LIntNull', 'realm::ArrayTimestamp': 'LTimestamp'}
FIXED = {'ObjectId': ('LObjectId', 12), 'UUID': ('LUuid', 16)}

# (regex on the class, function returning (generic prefix, type args) or None)
def classify(cls):
    m = re.fullmatch(r'realm::FloatDoubleNode<(realm::BasicArray<\w+>), ' + COND + '>', cls)
    if m:
        return 'fd', {'T': LEAF[m.group(1)], 'C': m.group(2)}
    m = re.fullmatch(r'realm::(Binary|Bool|Timestamp|Decimal)Node<' + COND + '>', cls)
    if m:
        return {'Binary': 'bn', 'Bool': 'bo', 'Timestamp': 'ts', 'Decimal': 'dn'}[m.group(1)], {'C': m.group(2)}
    m = re.fullmatch(r'realm::FixedBytesNode<' + COND + r', realm::(\w+), realm::ArrayFixedBytesNull<.*> ?>', cls)
    if m:
        t, n = FIXED[m.group(2)]
        return 'fb', {'C': m.group(1), 'T': t, 'N': n}
    m = re.fullmatch(r'realm::FixedBytesNodeBase<realm::(\w+), realm::ArrayFixedBytesNull<.*> ?>', cls)
    if m:
        t, n = FIXED[m.group(1)]
        return 'fbb', {'T': t, 'N': n}
    m = re.fullmatch(r'realm::IntegerNode<(realm::\w+), ' + COND + '>', cls)
    if m:
        return 'in', {'T': LEAF[m.group(1)], 'C': m.group(2)}
    m = re.fullmatch(r'realm::IntegerNodeBase<(realm::\w+)>', cls)
    if m:
        return 'inb', {'T': LEAF[m.group(1)]}
    m = re.fullmatch(r'realm::BetweenNode<(realm::\w+)>', cls)
    if m:
        return 'bt', {'T': LEAF[m.group(1)]}
    m = re.fullmatch(r'realm::StringNode<' + COND + '>', cls)
    if m:
        fam = {'Contains': 'sc', 'ContainsIns': 'si'}.get(m.group(1), 'sn')
        return fam, {'C': m.group(1)}
    m = re.fullmatch(r'realm::MixedNode<' + COND + '>', cls)
    if m:
        return 'mn', {'C': m.group(1)}
    m = re.fullmatch(r'realm::LinksToNode<' + COND + '>', cls)
    if m:
        return 'ln', {'C': m.group(1)}
    return None, None

SIG = {
    'dtor': ('this: *mut u8', ''),
    'clone': ('ret: *mut *mut u8, this: *const u8', ' -> *mut *mut u8'),
    'cluster_changed': ('this: *mut u8', ''),
    'describe': ('ret: *mut u8, this: *const u8, state: *mut u8', ' -> *mut u8'),
    'describe_condition': ('ret: *mut u8, this: *const u8', ' -> *mut u8'),
    'find_first_local': ('this: *mut u8, start: usize, end: usize', ' -> usize'),
    'find_all_local': ('this: *mut u8, start: usize, end: usize', ' -> usize'),
    'init': ('this: *mut u8, will_query_ranges: u32', ''),
    'has_search_index': ('this: *const u8', ' -> bool'),
    'index_based_keys': ('this: *mut u8', ' -> *const u8'),
    'table_changed': ('this: *mut u8', ''),
    'do_consume_condition': ('this: *mut u8, other: *mut u8', ' -> bool'),
}
ARGS = {
    'dtor': 'this', 'clone': 'ret, this', 'cluster_changed': 'this', 'describe': 'ret, this, state',
    'describe_condition': 'ret, this', 'find_first_local': 'this, start, end', 'find_all_local': 'this, start, end',
    'init': 'this, will_query_ranges', 'has_search_index': 'this', 'index_based_keys': 'this',
    'table_changed': 'this', 'do_consume_condition': 'this, other',
}


def body(fam, a, member, dkind, vt):
    """The generic call for one member, or None."""
    C, T, N = a.get('C'), a.get('T'), a.get('N')
    eq = 'true' if C == 'Equal' else 'false'
    if member == 'dtor':
        d = {'D0': 'd0', 'D1': 'd1', 'D2': 'd1'}[dkind]
        return {
            'fd': f'fd_{d}::<{T}, {vt}>', 'bn': f'bn_{d}::<{vt}>', 'bo': f'bo_{d}::<{vt}>',
            'ts': f'ts_{d}::<{vt}>', 'dn': f'dn_{d}::<{vt}>', 'fb': f'fb_{d}::<{T}, {vt}, {N}, {eq}>',
            'fbb': f'fb_d1::<{T}, {vt}, {N}, false>' if d == 'd1' else None,
            'in': f'in_{d}::<{T}, {vt}, {eq}>', 'inb': f'in_base_d2::<{T}, {vt}>' if d == 'd1' else None,
            'bt': f'bt_{d}::<{T}, {vt}>',
            'sn': f'sn_{d}::<{vt}>', 'sc': f'sc_{d}::<{vt}>', 'si': f'si_{d}::<{vt}>',
            'mn': f'mn_{d}::<{vt}>', 'ln': f'ln_{d}::<{vt}>',
        }[fam]
    table = {
        ('fd', 'clone'): f'fd_clone::<{T}, {vt}>',
        ('fd', 'cluster_changed'): f'fd_cluster_changed::<{T}>',
        ('fd', 'describe'): f'fd_describe::<{T}>',
        ('fd', 'describe_condition'): f'fd_describe_condition::<{C}>',
        ('fd', 'find_first_local'): f'fd_find_first_local::<{T}, {C}>',
        ('bn', 'clone'): f'bn_clone::<{vt}>',
        ('bn', 'cluster_changed'): 'bn_cluster_changed',
        ('bn', 'describe'): f'bn_describe::<{C}>',
        ('bn', 'find_first_local'): f'bn_find_first_local::<{C}>',
        ('bo', 'clone'): f'bo_clone::<{vt}>',
        ('bo', 'cluster_changed'): 'bo_cluster_changed',
        ('bo', 'describe'): f'bo_describe::<{C}>',
        ('bo', 'find_first_local'): f'bo_find_first_local::<{C}, {eq}>',
        ('bo', 'has_search_index'): 'bo_has_search_index',
        ('bo', 'index_based_keys'): 'bo_index_based_keys',
        ('bo', 'init'): f'bo_init::<{eq}>',
        ('bo', 'table_changed'): f'bo_table_changed::<{eq}>',
        ('ts', 'clone'): f'ts_clone::<{vt}>',
        ('ts', 'describe'): f'ts_describe::<{C}>',
        ('ts', 'find_first_local'): f'ts_find_first_local::<{C}, {eq}>',
        ('ts', 'has_search_index'): 'ts_has_search_index',
        ('ts', 'index_based_keys'): 'ts_index_based_keys',
        ('ts', 'init'): f'ts_init::<{eq}>',
        ('ts', 'table_changed'): f'ts_table_changed::<{eq}>',
        ('dn', 'clone'): f'dn_clone::<{vt}>',
        ('dn', 'describe'): f'dn_describe::<{C}>',
        ('dn', 'find_first_local'): f'dn_find_first_local::<{C}>',
        ('fb', 'clone'): f'fb_clone::<{T}, {vt}, {N}, {eq}>',
        ('fb', 'describe'): f'fb_eq_describe::<{T}, {N}>' if eq == 'true' else f'fb_describe::<{T}, {C}, {N}>',
        ('fb', 'find_first_local'): f'fb_eq_find_first_local::<{T}, {N}>' if eq == 'true'
        else f'fb_find_first_local::<{T}, {C}, {N}>',
        ('fb', 'do_consume_condition'): f'fb_eq_do_consume_condition::<{T}, {N}>',
        ('fb', 'has_search_index'): 'fb_eq_has_search_index',
        ('fb', 'index_based_keys'): f'fb_eq_index_based_keys::<{T}, {N}>',
        ('fb', 'init'): f'fb_eq_init::<{T}, {N}>',
        ('fbb', 'cluster_changed'): f'fb_cluster_changed::<{T}, {N}>',
        ('fbb', 'init'): 'fb_base_init',
        ('in', 'clone'): f'in_clone::<{T}, {vt}, {eq}>',
        ('in', 'describe'): f'in_eq_describe::<{T}>',
        ('in', 'describe_condition'): f'in_describe_condition::<{C}>',
        ('in', 'do_consume_condition'): f'in_eq_do_consume_condition::<{T}>',
        ('in', 'find_all_local'): f'in_eq_find_all_local::<{T}>' if eq == 'true' else f'in_find_all_local::<{T}, {C}>',
        ('in', 'find_first_local'): f'in_eq_find_first_local::<{T}>' if eq == 'true'
        else f'in_find_first_local::<{T}, {C}>',
        ('in', 'has_search_index'): 'in_eq_has_search_index',
        ('in', 'index_based_keys'): f'in_eq_index_based_keys::<{T}>',
        ('in', 'init'): f'in_eq_init::<{T}>',
        ('inb', 'cluster_changed'): f'in_cluster_changed::<{T}>',
        ('inb', 'describe'): f'in_base_describe::<{T}>',
        ('inb', 'init'): 'in_base_init',
        ('bt', 'clone'): f'bt_clone::<{T}, {vt}>',
        ('bt', 'cluster_changed'): f'bt_cluster_changed::<{T}>',
        ('bt', 'describe'): f'bt_describe::<{T}>',
        ('bt', 'find_first_local'): f'bt_find_first_local::<{T}>',
        ('bt', 'init'): 'bt_init',
        ('sn', 'clone'): f'sn_clone::<{vt}>',
        ('sn', 'describe_condition'): f'sn_describe_condition::<{C}>',
        ('sn', 'find_first_local'): f'sn_find_first_local::<{C}>',
        ('sn', 'init'): 'sn_init',
        ('sc', 'clone'): f'sc_clone::<{vt}>',
        ('sc', 'describe_condition'): f'sn_describe_condition::<{C}>',
        ('sc', 'find_first_local'): 'sc_find_first_local',
        ('sc', 'init'): 'sn_init',
        ('si', 'clone'): f'si_clone::<{vt}>',
        ('si', 'describe_condition'): f'sn_describe_condition::<{C}>',
        ('si', 'find_first_local'): 'si_find_first_local',
        ('si', 'init'): 'sn_init',
        ('mn', 'clone'): f'mn_clone::<{vt}>',
        ('mn', 'describe_condition'): f'mn_describe_condition::<{C}>',
        ('mn', 'find_first_local'): f'mn_find_first_local::<{C}>',
        ('ln', 'clone'): f'ln_clone::<{vt}>',
        ('ln', 'describe_condition'): f'ln_describe_condition::<{C}>',
    }
    return table.get((fam, member))


# Lines before the call, by member. A `bool` argument arrives in a 32-bit register.
PROLOGUE = {
    'init': '        // GCC leaves the upper bits of narrow argument registers undefined.\n'
            '        let will_query_ranges: bool = will_query_ranges as u8 != 0;\n',
}

# The `# Safety` section of each wrapper, by member.
LIVE = "`this` points to a live node of the class the symbol names"
SAFETY_DOC = {
    'dtor': LIVE + ", not used again (for `D0`, allocated with `operator new`).",
    'clone': "`ret` is storage for a `std::unique_ptr<ParentNode>`; " + LIVE + ".",
    'cluster_changed': LIVE + ", with its table and cluster set.",
    'describe': "`ret` is storage for a `std::string`; " + LIVE + "; `state` to a live `util::serializer::SerialisationState`.",
    'describe_condition': "`ret` is storage for a `std::string`; " + LIVE + ".",
    'find_first_local': LIVE + ", initialized, with its leaf set; `start..end` is within the leaf.",
    'find_all_local': LIVE + ", initialized, with its leaf set; `start..end` is within the leaf.",
    'init': LIVE + ", with its table set.",
    'has_search_index': LIVE + ", with its table set.",
    'index_based_keys': LIVE + ".",
    'table_changed': LIVE + ", with its table set.",
    'do_consume_condition': "`this` and `other` point to live nodes of the class the symbol names.",
}


vtables = {}   # class -> (rust name, mangled vtable)
for s, d in names.items():
    if d.startswith('vtable for '):
        vtables[d[len('vtable for '):]] = s

out = []
vts_used = {}
missing = []
for s in syms:
    d = names[s]
    if d.startswith(('vtable for ', 'typeinfo')):
        continue
    m = re.fullmatch(r'(.*)::(~?[\w]+)(?:\[abi:cxx11\])?\(.*\)(?: const)?', d)
    if not m:
        continue
    cls, member = m.group(1), m.group(2)
    fam, a = classify(cls)
    if fam is None:
        if re.search(r"Node(Base)?<", cls):
            missing.append(d + "  (no family)")
        continue
    dkind = None
    if member.startswith('~'):
        member = 'dtor'
        dkind = re.search(r'(D[012])Ev$', s).group(1)
    vt = None
    if cls in vtables:
        vt = 'Vt%d' % (list(vtables).index(cls))
        vts_used[vt] = (cls, vtables[cls])
    elif member in ('dtor', 'clone'):
        missing.append(d + '  (no vtable in list)')
        continue
    call = body(fam, a, member, dkind, vt)
    if call is None or member not in SIG:
        missing.append(d)
        continue
    params, ret = SIG[member]
    out.append(f'#[export_name = "{s}"]\n/// # Safety\n/// {SAFETY_DOC[member]}\n'
               f'pub unsafe extern "C-unwind" fn x_{len(out)}({params}){ret} {{\n'
               f'    // SAFETY: the caller guarantees `this` and the other pointers (see `# Safety`).\n'
               f'    unsafe {{\n{PROLOGUE.get(member, "")}        {call}({ARGS[member]})\n    }}\n}}')

print('//! Generated by migration/tools/gen_query_exports.py: the exported members of')
print('//! the node templates query.o instantiates. Do not edit by hand.')
print('#![allow(non_camel_case_types)]\n')
print('use super::cond::*;\nuse super::leaf::*;\nuse super::links_to::*;\nuse super::mixed_node::*;\nuse super::node::*;\nuse super::strings::*;\n')
for vt, (cls, mangled) in sorted(vts_used.items(), key=lambda kv: int(kv[0][2:])):
    print(f'/// `{cls}`')
    print(f'pub(crate) struct {vt};')
    print(f'impl Vt for {vt} {{\n    fn vt() -> *const u8 {{\n        extern "C" {{\n'
          f'            #[link_name = "{mangled}"]\n            static V: [usize; 0];\n        }}\n'
          f'        (&raw const V).cast::<u8>().wrapping_add(16)\n    }}\n}}')
print()
print('\n'.join(out))
for m in missing:
    print('unmapped:', m, file=sys.stderr)
