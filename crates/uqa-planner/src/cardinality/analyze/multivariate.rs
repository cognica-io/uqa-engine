//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Multivariate estimates over one sample of bound attributes and expressions.
//! Sort each dimension once under its SQL collation and retain equal-value ranks.
//! All projections and dependency tests then use the same equivalence classes.

use crate::cardinality::stored_column_statistics::limits;
use std::cmp::Ordering;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{
    ast::StatisticsKind,
    expr::{compare_typed_values_with_catalog_and_collation, SQLValueCatalog},
    postgres_sort::sort_by,
    schema::statistics::MAX_DIMENSIONS,
    SQLError,
};

mod combinations;
use combinations::Projection;

#[cfg(test)]
mod tests;

/// Columns are in attribute order followed by expressions in definition order.
/// All columns preserve sample row order, including SQL NULLs.
pub struct Dimension<'a> {
    pub attribute: i16,
    pub collation: u32,
    pub values: &'a [Value],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    numbers: [i16; MAX_DIMENSIONS],
    length: usize,
}

impl Attributes {
    pub fn as_slice(&self) -> &[i16] {
        &self.numbers[..self.length]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Distinct {
    pub attributes: Attributes,
    pub count: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dependency {
    pub determinants: Attributes,
    pub dependent: i16,
    pub degree: f64,
}

pub use uqa_sql::catalog::statistics::data::common::CommonGroup;

pub struct Estimates {
    pub distinct: Produced<Vec<Distinct>>,
    pub dependencies: Produced<Vec<Dependency>>,
    pub common: Produced<Vec<CommonGroup>>,
}

#[derive(Clone, Copy, Default)]
struct Row {
    rank: [usize; MAX_DIMENSIONS],
    wide: u16,
}

struct Sample<'a> {
    dimensions: &'a [Dimension<'a>],
    population: u64,
    rows: ProductionVec<'a, Row>,
    order: ProductionVec<'a, usize>,
    control: ProductionControl<'a>,
}

impl Dimension<'_> {
    fn compare(
        &self,
        a: usize,
        b: usize,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Ordering, SQLError> {
        match (&self.values[a], &self.values[b]) {
            (Value::Null, Value::Null) => Ok(Ordering::Equal),
            (Value::Null, _) => Ok(Ordering::Greater),
            (_, Value::Null) => Ok(Ordering::Less),
            (left, right) => compare_typed_values_with_catalog_and_collation(
                left,
                right,
                self.collation,
                control,
                catalog,
            ),
        }
    }
}

impl<'a> Sample<'a> {
    fn new(
        dimensions: &'a [Dimension<'a>],
        population: u64,
        catalog: Option<&dyn SQLValueCatalog>,
        control: ProductionControl<'a>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let count = dimensions.first().map_or(0, |c| c.values.len());
        if !(2..=MAX_DIMENSIONS).contains(&dimensions.len())
            || count == 0
            || population < count as u64
            || dimensions.iter().enumerate().any(|(i, d)| {
                d.values.len() != count
                    || d.attribute == 0
                    || dimensions[..i].iter().any(|p| p.attribute == d.attribute)
            })
        {
            return Err(SQLError::Internal(
                "invalid multivariate statistics sample".into(),
            ));
        }
        let mut rows = ProductionVec::new(control);
        let mut order = ProductionVec::new(control);
        rows.reserve(count)?;
        order.reserve(count)?;
        for i in 0..count {
            rows.push_copy(Row::default())?;
            order.push_copy(i)?;
        }
        for (index, column) in dimensions.iter().enumerate() {
            sort_by(order.as_mut_slice(), &control, &|&a, &b| {
                column.compare(a, b, catalog, &control)
            })?;
            let mut rank = 0;
            for (i, &row) in order.iter().enumerate() {
                control.check()?;
                if i > 0 && column.compare(order[i - 1], row, catalog, &control)? != Ordering::Equal
                {
                    rank += 1;
                }
                let key = &mut rows.as_mut_slice()[row];
                key.rank[index] = rank;
                if !limits::accepts_with_control(&column.values[row], &control)? {
                    key.wide |= 1 << index;
                }
            }
        }
        Ok(Self {
            dimensions,
            population,
            rows,
            order,
            control,
        })
    }

    fn sort(&mut self, projection: &Projection) -> Result<(), SQLError> {
        let rows = &self.rows;
        sort_by(self.order.as_mut_slice(), &self.control, &|&a, &b| {
            Ok(projection.compare(&rows[a], &rows[b]))
        })
    }

    fn measure(
        &self,
        projection: &Projection,
        distinct: &mut ProductionVec<'_, Distinct>,
        dependencies: &mut ProductionVec<'_, Dependency>,
        kinds: &[StatisticsKind],
    ) -> Result<(), SQLError> {
        let mut groups = 0_usize;
        let mut singletons = 0;
        let mut support = [0_usize; MAX_DIMENSIONS];
        let columns = projection.positions();
        let determinants = projection.attributes(self.dimensions);
        let dependencies_requested = kinds.contains(&StatisticsKind::Dependencies);
        let mut remaining = &self.order[..];
        while let Some(&first) = remaining.first() {
            self.control.check()?;
            let mut n = 1;
            while n < remaining.len()
                && projection.compare(&self.rows[first], &self.rows[remaining[n]])
                    == Ordering::Equal
            {
                self.control.check()?;
                n += 1;
            }
            let (group, tail) = remaining.split_at(n);
            groups += 1;
            singletons += usize::from(group.len() == 1);
            if dependencies_requested && columns.len() < self.dimensions.len() {
                self.supporting_rows(projection, group, &mut support)?;
            }
            remaining = tail;
        }
        if columns.len() > 1 && kinds.contains(&StatisticsKind::NDistinct) {
            let count = super::distribution::estimate_distinct(
                self.rows.len() as f64,
                groups as f64,
                singletons as f64,
                self.population as f64,
            );
            distinct.push_copy(Distinct {
                attributes: determinants,
                count,
            })?;
        }
        for (&count, dependent) in support.iter().zip(self.dimensions) {
            if count > 0 {
                dependencies.push_copy(Dependency {
                    determinants,
                    dependent: dependent.attribute,
                    degree: count as f64 / self.rows.len() as f64,
                })?;
            }
        }
        Ok(())
    }

    fn supporting_rows(
        &self,
        projection: &Projection,
        group: &[usize],
        support: &mut [usize; MAX_DIMENSIONS],
    ) -> Result<(), SQLError> {
        for (index, count) in support.iter_mut().enumerate().take(self.dimensions.len()) {
            if projection.positions().contains(&index) {
                continue;
            }
            let mask = projection.mask() | (1 << index);
            let mut rank = None;
            let mut accepted = 0;
            for &row in group {
                self.control.check()?;
                let row = &self.rows[row];
                if row.wide & mask != 0 {
                    continue;
                }
                if rank.is_some_and(|r| r != row.rank[index]) {
                    accepted = 0;
                    break;
                }
                accepted += 1;
                rank = Some(row.rank[index]);
            }
            *count += accepted;
        }
        Ok(())
    }
}

/// The caller retains previous results for disabled objects and empty samples.
pub fn collect(
    dimensions: &[Dimension<'_>],
    population: u64,
    kinds: &[StatisticsKind],
    target: usize,
    catalog: Option<&dyn SQLValueCatalog>,
    control: ProductionControl<'_>,
) -> Result<Estimates, SQLError> {
    let mut sample = Sample::new(dimensions, population, catalog, control)?;
    let mut distinct = ProductionVec::new(control);
    let mut dependencies = ProductionVec::new(control);
    let mut common = ProductionVec::new(control);
    let n = dimensions.len();
    for length in 1..=n {
        let full = length == n;
        let measurements = length > 1 && kinds.contains(&StatisticsKind::NDistinct)
            || !full && kinds.contains(&StatisticsKind::Dependencies);
        let frequencies = full && kinds.contains(&StatisticsKind::MCV);
        if !measurements && !frequencies {
            continue;
        }
        let mut projection = Projection::new(length);
        loop {
            sample.sort(&projection)?;
            if measurements {
                sample.measure(&projection, &mut distinct, &mut dependencies, kinds)?;
            }
            if frequencies {
                sample.frequencies(target, &mut common)?;
            }
            if !projection.advance(n) {
                break;
            }
        }
    }
    Ok(Estimates {
        distinct: distinct.finish()?,
        dependencies: dependencies.finish()?,
        common: common.finish()?,
    })
}

mod frequencies;
