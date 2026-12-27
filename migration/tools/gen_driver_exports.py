#!/usr/bin/env python3
"""Emit the Rust export table for the query_expression.hpp templates that
driver.o instantiates (one wrapper per C++ symbol).

    gen_driver_exports.py <needed-symbols.txt> <crate-src-dir> \
        > crates/realm-core-rs/src/parser/qe/exports.rs

<needed-symbols.txt> holds one mangled name per line (an optional leading size
column is ignored): the symbols the hybrid link takes from driver.o. Each
function is mapped from its demangled name to a generic function under
parser/qe/; vtables are referenced by name. Symbols the crate already exports
(any `export_name` under <crate-src-dir>) are skipped. Names no rule covers
are listed on stderr.
"""
import os
import re

# Each wrapper is an unsafe fn with a # Safety section and its body in one
# documented unsafe block; bodies that touch no argument are safe fns.
SAFE_BODY = re.compile(r'(true|false|\(\)|-?\d+|TableRef \{ table: core::ptr::null_mut\(\), version: 0 \}|misc::true_find_first\(start, end\)|misc::expression_init\(\))')
SAFE_DOC = ("///\n/// # Safety\n///\n/// The C++ member's own contract: every pointer argument points to a live\n"
            "/// object of the type the mangled name gives (`ret` to storage for the result).\n")
COM = "    // SAFETY: the caller's contract; the class's vtable is the one passed.\n"
def emit(d, s, n, params, rt, body):
    if SAFE_BODY.fullmatch(body.strip()):
        return '/// `%s`\n#[export_name = "%s"]\npub extern "C-unwind" fn x%d(%s)%s {\n    %s\n}' % (d, s, n, params, rt, body)
    b = '\n'.join(('        ' + l) if l.strip() else l for l in body.split('\n'))
    return ('/// `%s`\n%s#[export_name = "%s"]\npub unsafe extern "C-unwind" fn x%d(%s)%s {\n%s    unsafe {\n%s\n    }\n}'
            % (d, SAFE_DOC, s, n, params, rt, COM, b))

import subprocess
import sys

syms = []
for line in open(sys.argv[1]):
    parts = line.split()
    if parts:
        syms.append(parts[-1])
have = set()
for root, _, files in os.walk(sys.argv[2]):
    for f in files:
        if f.endswith('.rs') and not (root.endswith('qe') and f == 'exports.rs'):
            have |= set(re.findall(r'export_name = "([^"]+)"', open(os.path.join(root, f)).read()))
dem = subprocess.run(['c++filt'], input='\n'.join(syms), capture_output=True, text=True).stdout.split('\n')
names = dict(zip(syms, dem))

ELEM = {'long': 'EInt', 'bool': 'EBool', 'float': 'EFloat', 'double': 'EDouble',
        'realm::StringData': 'EString', 'realm::BinaryData': 'EBinary', 'realm::Timestamp': 'ETimestamp',
        'realm::Decimal128': 'EDecimal', 'realm::ObjectId': 'EObjectId', 'realm::UUID': 'EUuid',
        'realm::ObjKey': 'EObjKey', 'realm::ObjLink': 'EObjLink', 'realm::Mixed': 'EMixed',
        'realm::TypeOfValue': 'ETypeOfValue', 'realm::null': 'ENull', 'realm::Geospatial': 'EGeospatial'}

# Subexpr2<T>::get_type(): ColumnTypeTraits<T>::id (from the oracle object).
SUBEXPR2_TYPE = {'realm::TypeOfValue': 18, 'realm::Timestamp': 8, 'double': 10, 'bool': 1, 'float': 9,
                 'realm::BinaryData': 4, 'realm::ObjectId': 15, 'realm::UUID': 17, 'realm::Decimal128': 11,
                 'realm::ObjLink': 16, 'realm::ObjKey': 12, 'realm::null': -1, 'realm::Geospatial': 22}

# Each rule: (class regex, {method: (params, return, body)}). In a body, {T}
# is the element marker and {VT} the class's vptr (vtable + 16).
P_THIS = 'this: *mut u8'
P_CTHIS = 'this: *const u8'
P_EVAL = 'this: *mut u8, index: *mut u8, dest: *mut u8'
P_CLONE = 'ret: *mut *mut u8, this: *const u8'
P_MUT_CLONE = 'ret: *mut *mut u8, this: *mut u8'
P_DESC = 'ret: *mut u8, this: *const u8, state: *mut u8'
AGG_T = {'long', 'float', 'double', 'realm::Decimal128', 'realm::Mixed'}
ELL_T = {'realm::StringData', 'realm::BinaryData', 'realm::Mixed'}
# StorageType of ColumnsCollection<T>::evaluate<StorageType> -> crate element
STORAGE = {'long': 'I64', 'std::optional<long>': 'OptI64E', 'bool': 'Bool', 'std::optional<bool>': 'OptBoolE',
           'float': 'F32', 'double': 'F64', 'realm::StringData': 'StrE', 'realm::BinaryData': 'BinE',
           'realm::Timestamp': 'TsE', 'realm::Decimal128': 'Dec', 'realm::ObjectId': 'OidE',
           'std::optional<realm::ObjectId>': 'OptOidE', 'realm::UUID': 'UuidE',
           'std::optional<realm::UUID>': 'OptUuidE'}
RULES = [
    (r'realm::Value<(?P<T>.+)>', {
        'D1': (P_THIS, None, 'value::d1(this)'),
        'D0': (P_THIS, None, 'value::d0(this)'),
        'has_multiple_values': (P_CTHIS, 'bool', 'value::has_multiple_values(this)'),
        'has_single_value': (P_CTHIS, 'bool', 'value::has_single_value(this)'),
        'has_constant_evaluation': ('_this: *const u8', 'bool', 'true'),
        'get_comparison_type': (P_CTHIS, 'u16', 'value::get_comparison_type(this)'),
        'get_mixed': ('ret: *mut u8, this: *const u8', '*mut u8', 'value::get_mixed(ret, this)'),
        'evaluate': ('this: *mut u8, _index: *mut u8, dest: *mut u8', None, 'value::evaluate(this, dest)'),
        'clone': ('ret: *mut *mut u8, this: *const u8', '*mut *mut u8', 'value::clone(ret, this, {VT})'),
        'make_subexpr': ('ret: *mut *mut u8, this: *const u8', '*mut *mut u8', 'value::clone(ret, this, {VT})'),
        'description': ('ret: *mut u8, this: *const u8, state: *mut u8', '*mut u8',
                        'value::description::<{T}>(ret, this, state)'),
    }),
    (r'realm::Compare<realm::(?P<C>\w+)>', {
        'D1': (P_THIS, None, 'compare::d1(this)'),
        'D0': (P_THIS, None, 'compare::d0(this)'),
        'init': (P_THIS, 'f64', 'compare::init::<cond::{C}>(this)'),
        'find_first': ('this: *mut u8, start: usize, end: usize', 'usize',
                       'compare::find_first::<cond::{C}>(this, start, end)'),
        'description': ('ret: *mut u8, this: *const u8, state: *mut u8', '*mut u8',
                        'compare::description::<cond::{C}>(ret, this, state)'),
        'clone': ('ret: *mut *mut u8, this: *const u8', '*mut *mut u8', 'compare::clone(ret, this, {VT})'),
    }),
    (r'realm::ObjPropertyExpr<(?P<T>.+)>', {
        'clone': ('ret: *mut *mut u8, this: *const u8', '*mut *mut u8', 'obj_prop::clone::<{T}>(ret, this, {CVT})'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None,
                                 'obj_prop::collect_dependencies(this, tables)'),
        'description': ('ret: *mut u8, this: *const u8, state: *mut u8', '*mut u8',
                        'obj_prop::description(ret, this, state)'),
        'find_all': ('ret: *mut CxxVec<8>, this: *const u8, value: Mixed', '*mut CxxVec<8>',
                     'obj_prop::find_all::<{T}>(ret, this, value)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'obj_prop::get_base_table(this)'),
        'get_comparison_type': (P_CTHIS, 'u16', 'obj_prop::get_comparison_type(this)'),
        'has_indexes_in_link_map': (P_CTHIS, 'bool', 'obj_prop::has_indexes_in_link_map(this)'),
        'has_multiple_values': (P_CTHIS, 'bool', 'obj_prop::has_multiple_values(this)'),
        'has_search_index': (P_CTHIS, 'bool', 'obj_prop::has_search_index(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'obj_prop::set_base_table(this, table)'),
    }),
    (r'realm::SimpleQuerySupport<(?P<T>.+)>', {
        'evaluate': ('this: *mut u8, index: *mut u8, dest: *mut u8', None,
                     'obj_prop::sqs_evaluate::<{T}>(this, index, dest)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'obj_prop::sqs_set_cluster::<{T}>(this, cluster)'),
        'D1': (P_THIS, None, 'obj_prop::sqs_d1::<{T}>(this)'),
        'D0': (P_THIS, None, 'obj_prop::sqs_d0::<{T}>(this)'),
    }),
    (r'realm::Columns<(?P<T>long|bool|float|double)>', {
        'description': ('ret: *mut u8, this: *const u8, state: *mut u8', '*mut u8',
                        'obj_prop::description(ret, this, state)'),
        'evaluate': ('this: *mut u8, index: *mut u8, dest: *mut u8', None,
                     'obj_prop::col_evaluate::<{T}>(this, index, dest)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'obj_prop::col_set_cluster::<{T}>(this, cluster)'),
        'D1': (P_THIS, None, 'obj_prop::col_d1::<{T}>(this)'),
        'D0': (P_THIS, None, 'obj_prop::col_d0::<{T}>(this)'),
        'evaluate_internal<realm::ArrayInteger>': ('this: *mut u8, index: usize, dest: *mut u8', None,
            'obj_prop::col_evaluate_internal::<{T}, obj_prop::LInt>(this, index, dest)'),
        'evaluate_internal<realm::ArrayIntNull>': ('this: *mut u8, index: usize, dest: *mut u8', None,
            'obj_prop::col_evaluate_internal::<{T}, obj_prop::LIntNull>(this, index, dest)'),
        'evaluate_internal<realm::ArrayBoolNull>': ('this: *mut u8, index: usize, dest: *mut u8', None,
            'obj_prop::col_evaluate_internal::<{T}, obj_prop::LBoolNull>(this, index, dest)'),
        'evaluate_internal<realm::BasicArray<float> >': ('this: *mut u8, index: usize, dest: *mut u8', None,
            'obj_prop::col_evaluate_internal::<{T}, obj_prop::LFloat>(this, index, dest)'),
        'evaluate_internal<realm::BasicArray<double> >': ('this: *mut u8, index: usize, dest: *mut u8', None,
            'obj_prop::col_evaluate_internal::<{T}, obj_prop::LDouble>(this, index, dest)'),
    }),
    (r'realm::Columns<(?P<T>realm::(BinaryData|Decimal128|ObjectId|StringData|Timestamp|UUID))>', {
        'D1': (P_THIS, None, 'obj_prop::sqs_d1::<{T}>(this)'),
        'D0': (P_THIS, None, 'obj_prop::sqs_columns_d0::<{T}>(this)'),
    }),
    (r'realm::Columns<realm::Mixed>', {
        'Columns': ('p: *mut u8, other: *const u8', None, 'obj_prop::cm_copy(p, other, {VT})'),
        'description': ('ret: *mut u8, this: *const u8, state: *mut u8', '*mut u8',
                        'obj_prop::cm_description(ret, this, state)'),
        'evaluate': ('this: *mut u8, index: *mut u8, dest: *mut u8', None, 'obj_prop::cm_evaluate(this, index, dest)'),
        'has_path': (P_CTHIS, 'bool', 'obj_prop::cm_has_path(this)'),
        'has_path@thunk': (P_CTHIS, 'bool', 'obj_prop::cm_has_path(this.sub(8))'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'obj_prop::cm_set_base_table(this, table)'),
        'D1': (P_THIS, None, 'obj_prop::cm_d1(this)'),
        'D0': (P_THIS, None, 'obj_prop::cm_d0(this)'),
    }),
    (r'realm::ColumnsCollection<(?P<T>(?!realm::Mixed>).+)>', {
        'evaluate': (P_EVAL, None, 'coll::evaluate::<{T}>(this, index, dest)'),
        'evaluate@storage': (P_EVAL, None, 'coll::evaluate_storage::<{S}>(this, index, dest)'),
        'clone': (P_CLONE, '*mut *mut u8', 'coll::clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'coll::d1(this)'),
        'D0': (P_THIS, None, 'coll::d0(this)'),
        'size': ('ret: *mut u8, this: *mut u8', '*mut u8', 'coll::size(ret, this, {VTOF:realm::ColumnListSize<$T>})'),
        'size@thunk': ('ret: *mut u8, this: *mut u8', '*mut u8',
                       'coll::size(ret, this.sub(8), {VTOF:realm::ColumnListSize<$T>})'),
        'get_base_table': (P_CTHIS, 'TableRef', 'crate::query_expression::columns::columns_collection_get_base_table(this)'),
        'get_target_table': (P_CTHIS, 'TableRef', 'crate::query_expression::columns::columns_collection_get_target_table(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'crate::query_expression::columns::columns_collection_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'crate::query_expression::columns::columns_collection_set_cluster(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None,
                                 'crate::query_expression::columns::columns_collection_collect_dependencies(this, tables)'),
        'has_multiple_values': (P_CTHIS, 'bool', 'true'),
        'get_comparison_type': (P_CTHIS, 'u16', 'crate::query_expression::columns::columns_collection_get_comparison_type(this)'),
        'index': ('this: *mut u8, pe: *const u8', 'bool', 'crate::query_expression::columns::columns_collection_index(this, pe)'),
        'index@thunk': ('this: *mut u8, pe: *const u8', 'bool', 'crate::query_expression::columns::columns_collection_index(this.sub(8), pe)'),
        'description': (P_DESC, '*mut u8', 'crate::query_expression::columns::columns_collection_description(ret, this, state)'),
        'max_of': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Maximum:this}'),
        'min_of': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Minimum:this}'),
        'sum_of': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Sum:this}'),
        'avg_of': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Average:this}'),
        'max_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Maximum:this.sub(8)}'),
        'min_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Minimum:this.sub(8)}'),
        'sum_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Sum:this.sub(8)}'),
        'avg_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{AGG:Average:this.sub(8)}'),
        'get_element_length': (P_MUT_CLONE, '*mut *mut u8', '{ELL:this}'),
        'get_element_length@thunk': (P_MUT_CLONE, '*mut *mut u8', '{ELL:this.sub(8)}'),
    }),
    (r'realm::Columns<realm::Lst<(?P<T>(?!realm::Mixed>).+)> >', {
        'clone': (P_CLONE, '*mut *mut u8', 'coll::clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'coll::d1(this)'),
        'D0': (P_THIS, None, 'coll::d0(this)'),
        'has_search_index': (P_CTHIS, 'bool', 'coll::lst_string_has_search_index(this)'),
        'find_all': ('ret: *mut CxxVec<8>, this: *const u8, value: Mixed', '*mut CxxVec<8>',
                     'coll::lst_string_find_all(ret, this, value)'),
    }),
    (r'realm::Columns<realm::Set<(?P<T>.+)> >', {
        'clone': (P_CLONE, '*mut *mut u8', 'coll::clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'coll::d1(this)'),
        'D0': (P_THIS, None, 'coll::d0(this)'),
        'index': ('_this: *mut u8, _pe: *const u8', 'bool', 'false'),
        'index@thunk': ('_this: *mut u8, _pe: *const u8', 'bool', 'false'),
    }),
    (r'realm::Columns<realm::Lst<realm::Mixed> >', {
        'clone': (P_CLONE, '*mut *mut u8', 'coll::lst_mixed_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'coll::lst_mixed_d1(this)'),
        'D0': (P_THIS, None, 'coll::lst_mixed_d0(this)'),
        'description': (P_DESC, '*mut u8', 'coll::lst_mixed_description(ret, this, state)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'coll::lst_mixed_set_base_table(this, table)'),
        'evaluate': (P_EVAL, None, 'coll::lst_mixed_evaluate(this, index, dest)'),
    }),
    (r'realm::ColumnListSize<(?P<T>(?!realm::Mixed>).+)>', {
        'evaluate': (P_EVAL, None, 'coll::list_size::<{T}>(this, index, dest)'),
        'evaluate@storage': (P_EVAL, None, 'coll::list_size_storage::<{S}>(this, index, dest)'),
        'clone': (P_CLONE, '*mut *mut u8', 'coll::clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'coll::d1(this)'),
        'D0': (P_THIS, None, 'coll::d0(this)'),
    }),
    (r'realm::ColumnListElementLength<(?P<T>(?!realm::Mixed>).+)>', {
        'evaluate': (P_EVAL, None, 'coll::element_length_evaluate::<{T}>(this, index, dest)'),
        'clone': (P_CLONE, '*mut *mut u8', 'coll::element_length_clone(ret, this, {VT}, {VTOF:realm::ColumnsCollection<$T>})'),
        'D1': (P_THIS, None, 'coll::element_length_d1(this)'),
        'D0': (P_THIS, None, 'coll::element_length_d0(this)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'crate::query_expression::columns::element_length_get_base_table(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'crate::query_expression::columns::element_length_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'crate::query_expression::columns::element_length_set_cluster(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None,
                                 'crate::query_expression::columns::element_length_collect_dependencies(this, tables)'),
        'has_multiple_values': (P_CTHIS, 'bool', 'true'),
        'get_comparison_type': (P_CTHIS, 'u16', 'crate::query_expression::columns::element_length_get_comparison_type(this)'),
        'description': (P_DESC, '*mut u8', 'crate::query_expression::columns::element_length_description(ret, this, state)'),
    }),
    (r'realm::CollectionColumnAggregate<(?P<T>(?!realm::Mixed,)[^,]+), realm::aggregate_operations::(?P<O>\w+)<.*> >', {
        'evaluate': (P_EVAL, None, 'agg::evaluate::<{T}>({OP}, this, index, dest)'),
        'clone': (P_CLONE, '*mut *mut u8', 'agg::clone(ret, this, {VT}, {VTOF:realm::ColumnsCollection<$T>})'),
        'description': (P_DESC, '*mut u8', 'agg::description({OP}, ret, this, state)'),
        'get_type': (P_CTHIS, 'i32', 'agg::get_type(this)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'agg::get_base_table(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'agg::set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'agg::set_cluster(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None, 'agg::collect_dependencies(this, tables)'),
        'D1': (P_THIS, None, 'agg::d1(this)'),
        'D0': (P_THIS, None, 'agg::d0(this)'),
    }),
    (r'realm::SubColumns<(?P<T>.+)>', {
        'get_type': (P_CTHIS, 'i32', 'sca::sc_get_type::<{T}>()'),
        'clone': (P_CLONE, '*mut *mut u8', 'sca::sc_clone::<{T}>(ret, this, {VT}, {CVT})'),
        'get_base_table': (P_CTHIS, 'TableRef', 'sca::sc_get_base_table::<{T}>(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'sca::sc_set_base_table::<{T}>(this, table)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None, 'sca::sc_collect_dependencies::<{T}>(this, tables)'),
        'evaluate': (P_EVAL, None, '()'),
        'description': (P_DESC, '*mut u8', 'sca::sc_description(ret)'),
        'max_of': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Maximum:this}'),
        'min_of': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Minimum:this}'),
        'sum_of': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Sum:this}'),
        'avg_of': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Average:this}'),
        'max_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Maximum:this.sub(8)}'),
        'min_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Minimum:this.sub(8)}'),
        'sum_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Sum:this.sub(8)}'),
        'avg_of@thunk': (P_MUT_CLONE, '*mut *mut u8', '{SCA:Average:this.sub(8)}'),
        'D1': (P_THIS, None, 'sca::sc_d1::<{T}>(this)'),
        'D0': (P_THIS, None, 'sca::sc_d0::<{T}>(this)'),
    }),
    (r'realm::SubColumnAggregate<(?P<T>[^,]+), realm::aggregate_operations::(?P<O>\w+)<.*> >', {
        'evaluate': (P_EVAL, None, 'sca::sca_evaluate::<{T}>({OP}, this, index, dest)'),
        'clone': (P_CLONE, '*mut *mut u8', 'sca::sca_clone::<{T}>(ret, this, {VT}, {CVT})'),
        'description': (P_DESC, '*mut u8', 'sca::sca_description::<{T}>({OP}, ret, this, state)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'sca::sca_get_base_table::<{T}>(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'sca::sca_set_base_table::<{T}>(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'sca::sca_set_cluster::<{T}>(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None, 'sca::sca_collect_dependencies::<{T}>(this, tables)'),
        'D1': (P_THIS, None, 'sca::sca_d1::<{T}>(this)'),
        'D0': (P_THIS, None, 'sca::sca_d0::<{T}>(this)'),
    }),
    (r'realm::Operator<realm::(?P<A>Plus|Minus|Mul|Div)>', {
        'get_type': (P_CTHIS, 'i32', 'ops::operator_get_type(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'ops::operator_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'ops::operator_set_cluster(this, cluster)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'ops::operator_get_base_table(this)'),
        'get_comparison_type': (P_CTHIS, 'u16', 'ops::operator_get_comparison_type(this)'),
        'evaluate': (P_EVAL, None, 'ops::operator_evaluate(ops::Arith::{A}, this, index, dest)'),
        'description': (P_DESC, '*mut u8', 'ops::operator_description(ops::Arith::{A}, ret, this, state)'),
        'clone': (P_CLONE, '*mut *mut u8', 'ops::operator_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::operator_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::operator_d0(this, {VT})'),
    }),
    (r'realm::SizeOperator<realm::(?P<K>StringData|BinaryData|Mixed)>', {
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'ops::unary_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'ops::unary_set_cluster(this, cluster)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'ops::unary_get_base_table(this)'),
        'evaluate': (P_EVAL, None, 'ops::size_evaluate({SK}, this, index, dest)'),
        'description': (P_DESC, '*mut u8', 'ops::unary_description(ret, this, state, b"@size")'),
        'clone': (P_CLONE, '*mut *mut u8', 'ops::unary_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::unary_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::unary_d0(this, {VT})'),
    }),
    (r'realm::TypeOfValueOperator<realm::Mixed>', {
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'ops::unary_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'ops::unary_set_cluster(this, cluster)'),
        'get_base_table': (P_CTHIS, 'TableRef', 'ops::unary_get_base_table(this)'),
        'get_comparison_type': (P_CTHIS, 'u16', 'ops::unary_get_comparison_type(this)'),
        'evaluate': (P_EVAL, None, 'ops::type_of_value_evaluate(this, index, dest)'),
        'description': (P_DESC, '*mut u8', 'ops::unary_description(ret, this, state, b"@type")'),
        'clone': (P_CLONE, '*mut *mut u8', 'ops::unary_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::unary_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::unary_d0(this, {VT})'),
    }),
    (r'realm::Subexpr2<(?P<G>.+)>', {
        'get_type': (P_CTHIS, 'i32', '{GT}'),
    }),
    (r'realm::TrueExpression', {
        'D1': (P_THIS, None, '()'),
        'D0': (P_THIS, None, 'ops::true_expression_d0(this)'),
        'find_first': ('_this: *const u8, start: usize, end: usize', 'usize', 'misc::true_find_first(start, end)'),
        'set_base_table': ('_this: *mut u8, _table: TableRef', None, '()'),
        'set_cluster': ('_this: *mut u8, _cluster: *const u8', None, '()'),
        'get_base_table': (P_CTHIS, 'TableRef', 'TableRef {{ ptr: core::ptr::null_mut(), ver: 0 }}'),
        'description': (P_DESC, '*mut u8', 'misc::true_description(ret)'),
        'clone': (P_CLONE, '*mut *mut u8', 'misc::true_clone(ret, {VT})'),
    }),
    (r'realm::Expression', {
        'init': (P_THIS, 'f64', 'misc::expression_init()'),
    }),
    (r'realm::ObjPropertyBase', {
        'has_path': (P_CTHIS, 'bool', 'false'),
    }),
    (r'realm::Allocator', {
        'get_instance_version': (P_THIS, 'u64', 'misc::allocator_get_instance_version(this)'),
    }),
    (r'realm::BacklinkCount<long>', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::blc_clone(ret, this, {VT})'),
        'get_base_table': (P_CTHIS, 'TableRef', 'misc::blc_get_base_table(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'misc::blc_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'misc::blc_set_cluster(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None, 'misc::blc_collect_dependencies(this, tables)'),
        'evaluate': (P_EVAL, None, 'misc::blc_evaluate(this, index, dest)'),
        'description': (P_DESC, '*mut u8', 'misc::blc_description(ret, this, state)'),
        'D1': (P_THIS, None, 'ops::backlink_count_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::backlink_count_d0(this, {VT})'),
    }),
    (r'realm::ConstantStringValue', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::csv_clone(ret, this, {VT})'),
        'ConstantStringValue': ('this: *mut u8, sd: *const [usize; 2]', None, 'misc::csv_construct(this, sd, {VT})'),
        'D1': (P_THIS, None, 'ops::constant_string_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::constant_string_d0(this, {VT})'),
    }),
    (r'realm::ConstantBinaryValue', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::cbv_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::constant_binary_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::constant_binary_d0(this, {VT})'),
    }),
    (r'realm::ConstantMixedList', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::cml_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::constant_mixed_list_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::constant_mixed_list_d0(this, {VT})'),
    }),
    (r'realm::ConstantGeospatialValue', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::cgv_clone(ret, this, {VT})'),
        'D1': (P_THIS, None, 'ops::constant_geospatial_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::constant_geospatial_d0(this, {VT})'),
    }),
    (r'realm::SubQueryCount', {
        'clone': (P_CLONE, '*mut *mut u8', 'misc::sqc_clone(ret, this, {VT})'),
        'get_base_table': (P_CTHIS, 'TableRef', 'misc::sqc_get_base_table(this)'),
        'set_base_table': ('this: *mut u8, table: TableRef', None, 'misc::sqc_set_base_table(this, table)'),
        'set_cluster': ('this: *mut u8, cluster: *const u8', None, 'misc::sqc_set_cluster(this, cluster)'),
        'collect_dependencies': ('this: *const u8, tables: *mut CxxVec<4>', None, 'misc::sqc_collect_dependencies(this, tables)'),
        'evaluate': (P_EVAL, None, 'misc::sqc_evaluate(this, index, dest)'),
        'description': (P_DESC, '*mut u8', 'misc::sqc_description(ret, this, state)'),
        'D1': (P_THIS, None, 'ops::subquery_count_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::subquery_count_d0(this, {VT})'),
    }),
    (r'realm::GeoWithinCompare', {
        'D1': (P_THIS, None, 'ops::geo_within_compare_d1(this, {VT})'),
        'D0': (P_THIS, None, 'ops::geo_within_compare_d0(this, {VT})'),
    }),
]


def method_of(mangled, d):
    """(class, method) of a demangled member function name, or None."""
    m = re.match(r'std::unique_ptr<realm::Subexpr, std::default_delete<realm::Subexpr> > '
                 r'realm::make_subexpr<(realm::.+?), \1 const&>\(', d)
    if m:
        return m.group(1), 'make_subexpr'
    thunk = d.startswith('non-virtual thunk to ')
    if thunk:
        d = d[len('non-virtual thunk to '):]
    s = re.sub(r' const$', '', d)
    s = re.sub(r'^void ', '', s)
    # strip the parameter list (balanced from the end)
    if not s.endswith(')'):
        return None
    depth = 0
    for i in range(len(s) - 1, -1, -1):
        if s[i] == ')':
            depth += 1
        elif s[i] == '(':
            depth -= 1
            if depth == 0:
                break
    head = s[:i]
    head = re.sub(r'\[abi:cxx11\]$', '', head)
    # split class::method at the last top-level '::'
    depth = 0
    for j in range(len(head) - 1, 0, -1):
        c = head[j]
        if c == '>':
            depth += 1
        elif c == '<':
            depth -= 1
        elif c == ':' and depth == 0 and head[j - 1] == ':':
            cls, meth = head[:j - 1], head[j + 1:]
            break
    else:
        return None
    if meth.startswith('~'):
        meth = 'D0' if 'D0Ev' in mangled else 'D1' if ('D1Ev' in mangled or 'D2Ev' in mangled) else meth
    if thunk:
        meth += '@thunk'
    ms = re.fullmatch(r'evaluate<(.+)>', meth)
    if ms and ms.group(1).strip().replace(' >', '>') in STORAGE:
        return cls, 'evaluate@storage', STORAGE[ms.group(1).strip().replace(' >', '>')]
    return cls, meth


vtables = {}
for s, d in names.items():
    if d.startswith('vtable for '):
        vtables[d[len('vtable for '):]] = s


def vt_sym(cls):
    if cls in vtables:
        return vtables[cls]
    mm = subprocess.run(['c++filt'], input='_ZTV' + cls, capture_output=True, text=True).stdout
    raise SystemExit('no vtable for ' + cls)


out = []
used_vt = {}
missing = []
for s in syms:
    d = names[s]
    if s in have or d.startswith(('vtable for', 'typeinfo')):
        continue
    mc = method_of(s, d)
    done = False
    if mc:
        cls, meth = mc[0], mc[1]
        storage = mc[2] if len(mc) > 2 else None
        for pat, methods in RULES:
            m = re.fullmatch(pat, cls)
            if not m or meth not in methods:
                continue
            params, ret, body = methods[meth]
            raw = m.groupdict()
            args = {k: ELEM.get(v, v) for k, v in raw.items()}
            if 'O' in raw:
                args['OP'] = 'AggOp::' + {'Maximum': 'Max', 'Minimum': 'Min', 'Sum': 'Sum', 'Average': 'Avg'}[raw['O']]
            if 'K' in raw:
                args['SK'] = 'ops::SizeOf::' + ('Mixed' if raw['K'] == 'Mixed' else 'Data')
            if 'G' in raw:
                args['GT'] = str(SUBEXPR2_TYPE[raw['G']])
            if storage:
                args['S'] = 'crate::collection_parent::elem::' + storage
            def vt_ref(cname):
                v = vt_sym(cname)
                used_vt.setdefault(v, 'VT%d' % len(used_vt))
                return 'vp(&raw const %s)' % used_vt[v]
            def sub_vtof(mo):
                return vt_ref(mo.group(1).replace('$T', raw['T']))
            body = re.sub(r'\{VTOF:([^}]*)\}', sub_vtof, body)
            def sub_agg(mo):
                t = raw['T']
                if t not in AGG_T:
                    return 'coll::null_subexpr(ret)'
                agg = vt_ref('realm::CollectionColumnAggregate<%s, realm::aggregate_operations::%s<%s> >'
                             % (t, mo.group(1), t))
                return 'coll::aggregate(ret, %s, %s, %s)' % (mo.group(2), agg, vt_ref('realm::ColumnsCollection<%s>' % t))
            body = re.sub(r'\{AGG:(\w+):([^}]*)\}', sub_agg, body)
            def sub_sca(mo):
                t, o = raw['T'], mo.group(1)
                if t == 'realm::Timestamp' and o in ('Sum', 'Average'):
                    return 'coll::null_subexpr(ret)'
                agg = vt_ref('realm::SubColumnAggregate<%s, realm::aggregate_operations::%s<%s> >' % (t, o, t))
                return 'sca::sc_aggregate::<%s>(ret, %s, %s, %s)' % (ELEM[t], mo.group(2), agg, vt_ref('realm::Columns<%s>' % t))
            body = re.sub(r'\{SCA:(\w+):([^}]*)\}', sub_sca, body)
            def sub_ell(mo):
                t = raw['T']
                if t not in ELL_T:
                    return 'coll::null_subexpr(ret)'
                return 'coll::element_length(ret, %s, %s, %s)' % (
                    mo.group(1), vt_ref('realm::ColumnListElementLength<%s>' % t),
                    vt_ref('realm::ColumnsCollection<%s>' % t))
            body = re.sub(r'\{ELL:([^}]*)\}', sub_ell, body)
            if '{CVT}' in body:
                v = vt_sym('realm::Columns<%s>' % m.group('T'))
                used_vt.setdefault(v, 'VT%d' % len(used_vt))
                args['CVT'] = 'vp(&raw const %s)' % used_vt[v]
            if '{VT}' in body:
                v = vt_sym(cls)
                used_vt.setdefault(v, 'VT%d' % len(used_vt))
                args['VT'] = 'vp(&raw const %s)' % used_vt[v]
            body = body.format(**args)
            ps = []
            for prm in params.split(', '):
                name = prm.split(':')[0]
                if not name.startswith('_') and not re.search(r'\b%s\b' % name, body):
                    prm = '_' + prm
                ps.append(prm)
            params = ', '.join(ps)
            rt = ' -> ' + ret if ret else ''
            out.append(emit(d, s, len(out), params, rt, body))
            done = True
            break
    if not done:
        missing.append(d)

print('//! Generated by migration/tools/gen_driver_exports.py; do not edit.')
print('#![deny(unsafe_op_in_unsafe_fn)]')
print('#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]')
print('use super::elem::*;')
print('use super::{agg, coll, compare, misc, obj_prop, ops, sca, value};')
print('use crate::query_expression::AggOp;')
print('use crate::array_mixed::Mixed;')
print('use crate::query::cond;')
print('use crate::query_engine::{CxxVec, TableRef};')
print()
print('extern "C" {')
for v, n in used_vt.items():
    print('    #[link_name = "%s"]\n    static %s: [*const u8; 0];' % (v, n))
print('}')
print()
print('/// The address point of a vtable symbol (past offset-to-top and RTTI).\n#[inline]\nfn vp(vt: *const [*const u8; 0]) -> *const u8 {\n    vt.cast::<u8>().wrapping_add(16)\n}')
print()
print('\n\n'.join(out))
sys.stderr.write('%d wrappers, %d not covered\n' % (len(out), len(missing)))
for d in missing:
    sys.stderr.write('  ' + d + '\n')
