//! `ConstantGeospatialValue` and `GeoWithinCompare`.

use super::property::table_of;
use super::*;
use crate::geospatial::{read_point, GeoRegion, Geospatial};
use crate::throw::{throw_format, throw_runtime_error, Class as ErrorClass};
use crate::to_string::format;
use crate::types::Printable;

/// `type_Geospatial`
pub(crate) const TYPE_GEOSPATIAL: i32 = 22;

/// `GeoWithinCompare`: whether the points that links lead to are in a region.
pub(crate) struct GeoWithinCompare {
    link_map: LinkMap,
    bounds: Geospatial,
    region: GeoRegion,
    type_col: i64,
    coords_col: i64,
    comparison: Option<Comparison>,
}

impl Clone for GeoWithinCompare {
    fn clone(&self) -> Self {
        let bounds = self.bounds.clone(); // Throws
        let region = GeoRegion::new(&bounds); // Throws
        GeoWithinCompare {
            link_map: self.link_map.clone(),
            bounds,
            region,
            type_col: self.type_col,
            coords_col: self.coords_col,
            comparison: self.comparison,
        }
    }
}

impl GeoWithinCompare {
    /// `Columns<Link>::geo_within(bounds)`
    pub(crate) fn new(link_map: LinkMap, bounds: Geospatial, comparison: Option<Comparison>) -> Self {
        let region = GeoRegion::new(&bounds); // Throws
        let status = region.status();
        if !status.is_ok() {
            let reason = status.reason().unwrap_or_default();
            let args = [Printable::Value(&bounds), Printable::bytes(reason)];
            let fmt = c"Invalid region in GEOWITHIN query for parameter '%1': '%2'";
            throw_format(ErrorClass::InvalidArgument, status.code(), fmt, &args);
        }
        GeoWithinCompare { link_map, bounds, region, type_col: COLKEY_NULL, coords_col: COLKEY_NULL, comparison }
    }

    /// Whether the object at `key` of the target table has a point in the region.
    fn contains(&self, key: i64) -> bool {
        let target = self.link_map.target_table();
        let obj = table_of(&target).clusters.get(key); // Throws
        // SAFETY: `set_base_table` checked the types of the columns.
        let point = unsafe { read_point(&obj, self.type_col, self.coords_col) }; // Throws
        self.region.contains(point)
    }
}

impl Expression for GeoWithinCompare {
    fn find_first(&mut self, mut start: usize, end: usize) -> usize {
        while start < end {
            let mut found = false;
            match self.comparison.unwrap_or(Comparison::Any) {
                Comparison::Any => {
                    self.link_map.map_links(start, |key| {
                        found = self.contains(key); // Throws
                        !found // keep searching if not found, stop searching on first match
                    });
                    if found {
                        return start;
                    }
                }
                Comparison::All => {
                    self.link_map.map_links(start, |key| {
                        found = self.contains(key); // Throws
                        found // keep searching until the first non-match
                    });
                    if found {
                        return start; // all matched
                    }
                }
                Comparison::None => {
                    self.link_map.map_links(start, |key| {
                        found = self.contains(key); // Throws
                        !found // keep searching until the first match
                    });
                    if !found {
                        return start; // none matched
                    }
                }
            }
            start += 1;
        }
        NPOS
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
        let target = self.link_map.target_table();
        let target = table_of(&target);
        let column = |name: &[u8]| target.column_key(crate::types::StringData { data: name.as_ptr(), size: name.len() });
        self.coords_col = column(b"coordinates");
        self.type_col = column(b"type");
        let (coords, ty) = (self.coords_col, self.type_col);
        if coords == COLKEY_NULL
            || ty == COLKEY_NULL
            || !is_list(coords)
            || col_type(coords) != i64::from(crate::types::data_type::DOUBLE)
            || col_type(ty) != i64::from(crate::types::data_type::STRING)
            || is_collection(ty)
        {
            let desc = text::with_empty_state(core::ptr::null_mut(), |none| self.description(none)); // Throws
            let fmt = c"Query '%1' links to data in the wrong format for a geoWithin query";
            throw_runtime_error(&format(fmt, &[Printable::bytes(&desc)]));
        }
        if !target.is_embedded() {
            let name = crate::table::objects::get_class_name(target);
            let fmt = c"A GEOWITHIN query can only operate on a link to an embedded class but '%1' is at the top level";
            throw_runtime_error(&format(fmt, &[crate::to_string::string_printable(name)]));
        }
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.link_map.set_cluster(cluster);
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, COLKEY_NULL)); // Throws
        desc.extend_from_slice(b" GEOWITHIN ");
        desc.extend(crate::ostream::OStream::text_of(|out| self.bounds.print(out))); // Throws
        desc
    }

    fn clone_box(&self) -> Box<dyn Expression> {
        Box::new(self.clone())
    }
}
