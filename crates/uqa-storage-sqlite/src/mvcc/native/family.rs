//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native physical family IDs are durable format assignments. Append new IDs; never reorder or reuse an existing assignment.

use super::layout::NativeRecordLayout;

const LAYOUT_GROUPS: &[&[NativeRecordLayout]] = &[
    super::layout::LAYOUTS,
    super::standalone_graph::schema::LAYOUTS,
    &[
        super::diskann::LAYOUT,
        super::diskann::ORIGINS_LAYOUT,
        super::diskann::CHANGES_LAYOUT,
        super::populations::schema::HEADER,
        super::populations::schema::WITNESS,
        super::sequence_values::LAYOUT,
        super::foreign_servers::LAYOUT,
        super::tuple_marks::LAYOUT,
        super::multixact::LAYOUT,
        super::model_records::LAYOUT,
        super::heap::LAYOUT,
        super::vector_sums::LAYOUT,
    ],
];

fn layout_at(mut index: usize) -> Option<&'static NativeRecordLayout> {
    for &layouts in LAYOUT_GROUPS {
        if let Some(layout) = layouts.get(index) {
            return Some(layout);
        }
        index -= layouts.len();
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum NativeRecordFamily {
    Analyzers = 1,
    BtreeIndexEntries = 2,
    BtreeIndexRepairs = 3,
    BtreeIndexes = 4,
    CacheRevisions = 5,
    CatalogIndexes = 6,
    ColumnStats = 7,
    DocLengths = 8,
    DocumentBlobs = 9,
    Documents = 10,
    FieldStats = 11,
    ForeignServers = 12,
    ForeignTables = 13,
    GraphEdges = 14,
    GraphMembership = 15,
    GraphPathIndexState = 16,
    GraphPathPairs = 17,
    GraphVertices = 18,
    HNSWEdges = 19,
    HNSWIndexes = 20,
    HNSWNodes = 21,
    IVFAssignments = 22,
    IVFCentroids = 23,
    IVFIndexes = 24,
    Metadata = 25,
    Models = 26,
    NamedGraphs = 27,
    OccurrenceClusters = 28,
    OccurrenceDocuments = 29,
    OccurrenceFields = 30,
    OccurrenceFormats = 31,
    OccurrenceLengths = 32,
    PathIndexes = 33,
    PostingClusters = 34,
    PostingDocuments = 35,
    Relations = 36,
    Schemas = 37,
    ScoringParams = 38,
    Sequences = 39,
    TableFieldAnalyzers = 40,
    Tables = 41,
    Vectors = 42,
    Views = 43,
    TableOwners = 44,
    GraphLookups = 45,
    OccurrenceSkips = 46,
    OccurrenceBlockMax = 47,
    OccurrenceGuards = 48,
    VectorGuards = 49,
    StandaloneGraphScopes = 50,
    StandaloneGraphMetadata = 51,
    StandaloneGraphCatalog = 52,
    StandaloneGraphVertices = 53,
    StandaloneGraphEdges = 54,
    StandaloneGraphMembership = 55,
    StandaloneGraphLookups = 56,
    DiskANNRecords = 57,
    VectorOrigins = 58,
    VectorChanges = 59,
    VectorPopulations = 60,
    VectorPopulationWitnesses = 61,
    SequenceValues = 62,
    ForeignServerMetadata = 63,
    TupleMarks = 64,
    MultiXacts = 65,
    ModelRecords = 66,
    RetiredHeaps = 67,
    VectorSums = 68,
}

impl NativeRecordFamily {
    /// The durable format assigns consecutive IDs starting at one. Validate every registration at compile time.
    pub(super) const COUNT: usize = {
        let mut count = 0;
        let mut group = 0;
        while group < LAYOUT_GROUPS.len() {
            let layouts = LAYOUT_GROUPS[group];
            let mut index = 0;
            while index < layouts.len() {
                count += 1;
                assert!(layouts[index].family.id() as usize == count);
                index += 1;
            }
            group += 1;
        }
        count
    };

    pub const fn id(self) -> u16 {
        self as u16
    }

    pub fn from_id(id: u16) -> Option<Self> {
        layout_at(usize::from(id).checked_sub(1)?).map(|layout| layout.family)
    }

    pub fn layout(self) -> &'static NativeRecordLayout {
        layout_at(usize::from(self.id()) - 1).expect("registered native record family")
    }

    pub(crate) fn is_standalone_graph(self) -> bool {
        (Self::StandaloneGraphScopes.id()..=Self::StandaloneGraphLookups.id()).contains(&self.id())
    }

    pub fn all() -> impl ExactSizeIterator<Item = Self> + DoubleEndedIterator {
        (0..Self::COUNT).map(|index| {
            layout_at(index)
                .expect("registered native record family")
                .family
        })
    }
}
