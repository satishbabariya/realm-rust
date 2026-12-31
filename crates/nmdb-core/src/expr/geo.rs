//! `ConstantGeospatialValue` and `GeoWithinCompare`.

use super::property::table_of;
use super::*;
use crate::error::{Error, OrThrow};
use crate::geospatial::{read_point, GeoRegion, Geospatial};
use crate::throw::Class as ErrorClass;
use crate::to_string::format;
use crate::types::Printable;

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
    pub(crate) fn new(link_map: LinkMap, bounds: Geospatial, comparison: Option<Comparison>) -> Result<Self, Error> {
        let region = GeoRegion::new(&bounds); // Throws
        let status = region.status();
        if !status.is_ok() {
            let reason = status.reason().unwrap_or_default();
            let args = [Printable::Value(&bounds), Printable::bytes(reason)];
            let fmt = c"Invalid region in GEOWITHIN query for parameter '%1': '%2'";
            return Err(Error::new(ErrorClass::InvalidArgument, status.code(), format(fmt, &args)));
        }
        let mut compare =
            GeoWithinCompare { link_map, bounds, region, type_col: COLKEY_NULL, coords_col: COLKEY_NULL, comparison };
        compare.find_columns()?;
        Ok(compare)
    }

    /// Finds the columns of the place in the table that the links lead to. An error if they do not lead to places.
    fn find_columns(&mut self) -> Result<(), Error> {
        let target = self.link_map.target_table();
        let target = table_of(&target);
        let column = |name: &[u8]| target.column_key(name);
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
            let desc = self.description(&mut State::new(None)); // Throws
            let fmt = c"Query '%1' links to data in the wrong format for a geoWithin query";
            return Err(Error::foreign(ErrorClass::StdRuntimeError, format(fmt, &[Printable::bytes(&desc)])));
        }
        if !target.is_embedded() {
            let name = crate::table::objects::get_class_name(target);
            let fmt = c"A GEOWITHIN query can only operate on a link to an embedded class but '%1' is at the top level";
            return Err(Error::foreign(ErrorClass::StdRuntimeError, format(fmt, &[Printable::bytes(name)])));
        }
        Ok(())
    }

    /// Whether the object at `key` of the target table has a point in the region.
    fn contains(&self, key: i64) -> bool {
        let target = self.link_map.target_table();
        let obj = table_of(&target).clusters.get(key); // Throws
        let point = read_point(&obj, self.type_col, self.coords_col); // Throws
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
        self.find_columns().or_throw()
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
        desc.extend(crate::ostream::OStream::text_of(|out| crate::printable::Print::print(&self.bounds, out))); // Throws
        desc
    }

    fn clone_box(&self) -> Box<dyn Expression> {
        Box::new(self.clone())
    }
}
