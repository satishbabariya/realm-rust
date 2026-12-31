//! Properties: `PathNode`, `PropertyNode` and `SubqueryNode`.

use super::columns::select;
use super::link_chain::LinkChain;
use super::subexpr::Subexpr;
use super::*;
use crate::col_key::col_type;
use crate::parser::syntax::{ConditionId, Path, Property, Quantifier};
use crate::path_element::PathElement;
use crate::table::columns::get_opposite_column;
use crate::types::{data_type, TableRef};

/// An error whose last value is the item.
fn error_for_item(fmt: &CStr, values: &[Printable], item: &PathItem) -> Error {
    let error = |item: &PathElement| {
        let mut values = values.to_vec();
        values.push(Printable::Value(item));
        error_fmt(QueryError::Query, fmt, &values)
    };
    match item {
        PathItem::Key(key) => PathElement::with_key(key, |item| error(item)),
        PathItem::Index(ndx) => error(&PathElement::index(*ndx)),
        PathItem::All => error(&PathElement::ALL),
    }
}

impl Path {
    /// `resolve_arg(driver)`: gets the names of an argument like `$K0`.
    fn resolve_argument(&mut self, args: &Arguments) -> Result<()> {
        if self.argument.is_empty() {
            return Ok(());
        }
        if !self.items.is_empty() {
            return Err(error_text(QueryError::Query, b"Key path argument cannot be mixed with other elements"));
        }
        let text = args.get_key_path(&self.argument)?;
        let text = text.split(|&c| c == 0).next().unwrap_or_default();
        for name in text.split(|&c| c == b'.') {
            self.add(PathItem::Key(name.to_vec())).expect("this is a name");
        }
        Ok(())
    }
}

impl<'a> Driver<'a> {
    /// `PathNode::visit`: follows the links of a path. Returns also the index of the first item that is not one.
    fn follow(&self, path: &Path, quantifier: Option<Quantifier>) -> Result<(LinkChain<'a>, usize)> {
        let mut chain = LinkChain::new(self.base_table, quantifier);
        for (ndx, item) in path.items.iter().enumerate() {
            if let PathItem::Key(name) = item {
                let name = self.mapping.translate(chain.current_table, name)?;
                if let Some(names) = name.strip_prefix(b"@links.") {
                    self.backlink(&mut chain, names)?;
                    continue;
                }
                if name == b"@values" {
                    if !chain.links.last().is_some_and(|link| is_dictionary(link.column)) {
                        return Err(error_text(QueryError::Query, b"@values only allowed on dictionaries"));
                    }
                    continue;
                }
                // The variable of a subquery has an empty name.
                if name.is_empty() || chain.link(&name) {
                    continue;
                }
                // A property has precedence over a key.
                if column_key(chain.current_table, &name).is_some() {
                    return Ok((chain, ndx));
                }
            }
            if !chain.index(item) {
                return Ok((chain, ndx));
            }
        }
        Ok((chain, path.items.len()))
    }

    /// `backlink(chain, table_name, column_name)`: follows the links to the objects, for `table.column`.
    fn backlink(&self, chain: &mut LinkChain<'a>, names: &[u8]) -> Result<()> {
        let (table_name, column_name) = match names.iter().position(|&c| c == b'.') {
            Some(dot) => (&names[..dot], &names[dot + 1..]),
            None => (names, names),
        };
        let table_name = self.mapping.translate_table_name(table_name)?;
        let origin = self.group().table_ref_by_name(&table_name); // Throws
        let mut column_name = column_name.to_vec();
        let mut column = None;
        if origin != TableRef::NULL {
            let origin = origin.table();
            column_name = self.mapping.translate(origin, &column_name)?;
            column = column_key(origin, &column_name).map(|column| get_opposite_column(origin, column));
        }
        let Some(column) = column else {
            let origin_name = table_name.strip_prefix(b"class_").unwrap_or(&table_name);
            let fmt = c"No property '%1' found in type '%2' which links to type '%3'";
            let values =
                [Printable::bytes(&column_name), Printable::bytes(origin_name), class_name(chain.current_table)];
            return Err(error_fmt(QueryError::Query, fmt, &values));
        };
        chain.add(column); // Throws
        Ok(())
    }

    /// `ParserDriver::column(chain, path)`: the property at the index, which then is that of the item after it.
    fn column(&self, chain: &mut LinkChain<'a>, path: &Path, ndx: &mut usize) -> Result<Subexpr> {
        if *ndx == path.items.len() {
            match chain.links.last() {
                Some(last) if last.index == PathItem::All => return Ok(chain.last_link()), // Throws
                Some(_) => {
                    // The property has the elements that the link has not.
                    chain.pop(); // Throws
                    *ndx -= 2;
                }
                // There is only the variable of a subquery.
                None => {}
            }
        }
        let name = match path.items.get(*ndx) {
            Some(item) => self.mapping.translate(chain.current_table, key_of(item)?)?,
            None => Vec::new(),
        };
        *ndx += 1;
        chain.column(&name, *ndx < path.items.len())?.ok_or_else(|| {
            let values = [class_name(chain.current_table), Printable::bytes(&name)];
            error_fmt(QueryError::Query, c"'%1' has no property '%2'", &values)
        })
    }

    /// `PropertyNode::visit`. Returns also the links to the property.
    ///
    /// As in C++, this takes what comes after the property out of its path. A second visit sees empty names there.
    pub(super) fn property(&self, property: &mut Property) -> Result<(Subexpr, LinkChain<'a>)> {
        let path = &mut property.path;
        path.resolve_argument(self.args)?;
        if path.items.last().is_some_and(|item| matches!(item, PathItem::Key(key) if key == b"@links")) {
            // The number of all links to the object.
            property.identifier = b"@links".to_vec();
            path.items.pop();
            let (chain, _) = self.follow(path, property.quantifier)?;
            return Ok((chain.backlink_count(), chain)); // Throws
        }
        let (mut chain, mut ndx) = self.follow(path, property.quantifier)?;
        match path.items.get(ndx) {
            Some(PathItem::Key(name)) => property.identifier = name.clone(),
            Some(item) => return Err(error_for_item(c"[%1] not expected", &[], item)),
            None => {}
        }
        let expression = self.column(&mut chain, path, &mut ndx)?;

        let rest = path.items.get_mut(ndx..).unwrap_or_default();
        let items: Vec<PathItem> = rest
            .iter_mut()
            .map(|item| match item {
                PathItem::Key(key) => PathItem::Key(std::mem::take(key)),
                item => item.clone(),
            })
            .collect();
        if items.len() > 1 && expression.data_type() != TYPE_MIXED {
            return Err(error_text(QueryError::Query, b"Only Property of type 'any' can have nested collections"));
        }
        let expression = if let Ok(expression) = select(expression, &items) {
            expression // Throws
        } else {
            let names = [class_name(chain.current_table), Printable::bytes(&property.identifier)];
            let PathItem::Key(name) = &items[0] else {
                let fmt = c"Property '%1.%2' does not support index '%3'";
                return Err(error_for_item(fmt, &names, &items[0]));
            };
            if property.post_op.is_none() && name.eq_ignore_ascii_case(b"length") {
                path.items.pop();
                if let Some(length) = self.element_length(path, property.quantifier)? {
                    return Ok((length, chain));
                }
            }
            let [class, identifier] = names;
            let fmt = c"Property '%1.%2' has no property '%3'";
            return Err(error_fmt(QueryError::Query, fmt, &[class, identifier, Printable::bytes(name)]));
        };
        let expression = match &property.post_op {
            Some(op) => op.apply(expression)?,
            None => expression,
        };
        Ok((expression, chain))
    }

    /// The lengths of the elements of the property at the end of the path, if it is a list of text.
    fn element_length(&self, path: &Path, quantifier: Option<Quantifier>) -> Result<Option<Subexpr>> {
        let (mut chain, _) = self.follow(path, quantifier)?;
        let Some(PathItem::Key(name)) = path.items.last() else { return Ok(None) };
        let Some(list) = chain.column(name, false)? else { return Ok(None) };
        Ok(list.0.as_column_list().and_then(|list| list.element_length()).map(Subexpr))
        // Throws
    }

    /// `SubqueryNode::visit`
    pub(super) fn subquery(&mut self, property: &Property, variable: &[u8], condition: ConditionId) -> Result<Subexpr> {
        if variable.len() < 2 || variable[0] != b'$' {
            let fmt = c"The subquery variable '%1' is invalid. The variable must start with '$' and cannot be empty; for example '$x'.";
            return Err(error_fmt(QueryError::Syntax, fmt, &[Printable::bytes(variable)]));
        }
        let items = &property.path.items;
        let (chain, ndx) = self.follow(&property.path, property.quantifier)?;
        let (name, column) = match items.get(ndx) {
            Some(item) => (key_of(item)?, column_key(chain.current_table, key_of(item)?)),
            None => {
                // The name is only for a message. C++ also makes a string of an index.
                let name = if let Some(PathItem::Key(name)) = items.last() { name } else { &b""[..] };
                (name, chain.links.last().map(|link| link.column))
            }
        };
        let column = column.unwrap_or(crate::table::COLKEY_NULL);
        if is_list(column) && col_type(column) != data_type::LINK {
            let fmt = c"A subquery can not operate on a list of primitive values (property '%1')";
            return Err(error_fmt(QueryError::Query, fmt, &[Printable::bytes(name)]));
        }
        if !is_list(column) && col_type(column) != TYPE_BACKLINK {
            let fmt = c"A subquery must operate on a list property, but '%1' is type '%2'";
            return Err(error_fmt(QueryError::Query, fmt, &[Printable::bytes(name), type_name(col_type(column))]));
        }

        let table = std::mem::replace(&mut self.base_table, chain.current_table);
        if !self.mapping.add_property(self.base_table, variable, b"") {
            let fmt = c"Unable to create a subquery expression with variable '%1' since an identical variable already exists in this context";
            return Err(error_fmt(QueryError::Query, fmt, &[Printable::bytes(variable)]));
        }
        let query = self.condition(condition)?;
        self.mapping.remove_property(self.base_table, variable);
        self.base_table = table;
        Ok(chain.subquery(&query)) // Throws
    }
}
