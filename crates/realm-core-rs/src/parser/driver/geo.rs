//! `GeoWithinNode::visit`: links to places in an area.

use core::mem::MaybeUninit;

use super::args::{parse_number, Argument};
use super::*;
use crate::error::catch;
use crate::geospatial::{GeoPoint, Geospatial};
use crate::parser::qe::geo_cmp::columns_link_geo_within;
use crate::parser::syntax::{Area, Condition, Point, Property};
use crate::types::data_type;

/// What comes before the text of an area, to make it a query.
const PREFIX: &[u8] = b"simulated GEOWITHIN ";

impl From<&Point> for GeoPoint {
    fn from(point: &Point) -> Self {
        let &Point { longitude, latitude, altitude } = point;
        GeoPoint { longitude, latitude, altitude: altitude.unwrap_or(f64::NAN) }
    }
}

impl Area {
    /// The shape, or `None` if the area is an argument.
    fn shape(&self) -> Option<Geospatial> {
        Some(match self {
            Area::Box(lo, hi) => Geospatial::of_box(lo.into(), hi.into()),
            Area::Circle(center, radius) => Geospatial::of_circle(center.into(), *radius),
            Area::Polygon(rings) => {
                Geospatial::of_polygon(rings.iter().map(|ring| ring.iter().map(GeoPoint::from).collect::<Vec<_>>()))
            }
            Area::Argument(_) => return None,
        })
    }
}

/// The area for the text of the argument at `ndx`.
fn parse_area(text: &[u8], ndx: usize) -> Option<Area> {
    let query = [PREFIX, text].concat();
    let mut query = catch(Class::StdException, || parse(&query, &Arguments::NotAllowed)).unwrap_or_else(|error| {
        // The user does not know about the text before the area.
        let mut message = error.what().to_vec();
        if let Some(start) = message.windows(PREFIX.len()).position(|part| part == PREFIX) {
            message.drain(start..start + PREFIX.len());
        }
        let fmt = c"Invalid syntax in serialized geospatial object at argument %1: '%2'";
        throw_fmt(QueryError::Query, fmt, &[Printable::uint(ndx as u64), Printable::bytes(&message)])
    });
    match query.tree.take_condition(query.condition) {
        Condition::GeoWithin { area, .. } => Some(area),
        // The text has more than an area. C++ does not check this.
        _ => None,
    }
}

impl Driver<'_> {
    pub(super) fn geo_within(&self, property: &mut Property, area: &Area) -> Query {
        let (links, _) = self.property(property); // Throws
        let Some(links) = links.link_column().filter(|_| links.data_type() == data_type::LINK) else {
            let fmt = c"The left hand side of 'geoWithin' must be a link to geoJSON formatted data. But the provided type is '%1'";
            throw_fmt(QueryError::Query, fmt, &[type_name(links.data_type())])
        };
        let shape = match area {
            Area::Argument(argument) => self.area_argument(parse_number(&argument[1..])), // Throws
            area => area.shape().expect("this is not an argument"),
        };
        let mut shape = core::mem::ManuallyDrop::new(shape);
        let mut query = MaybeUninit::<Query>::uninit();
        // SAFETY: this constructs the query. The shape is moved out.
        unsafe {
            columns_link_geo_within(query.as_mut_ptr().cast(), links.0, (&raw mut shape).cast()); // Throws
            query.assume_init()
        }
    }

    /// The shape for an argument, which must have an area.
    fn area_argument(&self, ndx: usize) -> Geospatial {
        let argument = if self.args.is_null(ndx) { None } else { Some(self.args.get(ndx)) };
        let Some(Argument::String(text)) = argument else {
            let data_type = argument.map_or(-1, |argument| argument.data_type());
            let fmt = c"The right hand side of 'geoWithin' must be a geospatial constant value. But the provided type is '%1'";
            throw_fmt(QueryError::Query, fmt, &[type_name(data_type)])
        };
        let area = parse_area(self.args.bytes(text), ndx); // Throws
        let Some((area, shape)) = area.and_then(|area| area.shape().map(|shape| (area, shape))) else {
            // The text can itself be like `$0`.
            let fmt = c"The right hand side of 'geoWithin' must be a valid Geospatial value, got '%1'";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(b"NULL")])
        };
        if let Some(reason) = shape.status().reason() {
            let fmt = c"The Geospatial query argument region is invalid: '%1'";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(reason)]);
        }
        area.shape().expect("it has a shape")
    }
}
