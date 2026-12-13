//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A table or schema membership follows either owner. Referenced attributes require a cascading drop.

use super::{ColumnScope, DependencyBuilder, MemberObject, References};
use uqa_sql::{
    catalog::dependencies::{
        DependencyKind, ObjectAddress, NAMESPACE_CLASS, PUBLICATION_CLASS,
        PUBLICATION_NAMESPACE_CLASS, PUBLICATION_RELATION_CLASS, RELATION_CLASS,
    },
    SQLError,
};

impl DependencyBuilder<'_> {
    pub(super) fn record_publications(&mut self) -> Result<(), SQLError> {
        for (name, row) in self.catalog.snapshot().definitions.publications.iter() {
            let publication = ObjectAddress::whole(PUBLICATION_CLASS, row.oid.get());
            self.objects.add_member(
                publication.class_id,
                publication.object_id,
                MemberObject::Publication(name.clone()),
            );
            for schema in &row.schemas {
                let member = ObjectAddress::whole(PUBLICATION_NAMESPACE_CLASS, schema.oid.get());
                let target = ObjectAddress::whole(NAMESPACE_CLASS, schema.namespace.get());
                self.objects.add_member(
                    member.class_id,
                    member.object_id,
                    MemberObject::PublicationMember {
                        publication: row.oid.get(),
                        target,
                    },
                );
                self.recorder
                    .record(member, publication, DependencyKind::Auto);
                self.recorder.record(member, target, DependencyKind::Auto);
            }
            for table in &row.tables {
                let member = ObjectAddress::whole(PUBLICATION_RELATION_CLASS, table.oid.get());
                let oid = table.relation.get();
                let target = ObjectAddress::whole(RELATION_CLASS, oid);
                self.objects.add_member(
                    member.class_id,
                    member.object_id,
                    MemberObject::PublicationMember {
                        publication: row.oid.get(),
                        target,
                    },
                );
                self.recorder
                    .record(member, publication, DependencyKind::Auto);
                self.recorder.record(member, target, DependencyKind::Auto);
                let mut columns = References::default();
                for &number in &table.columns {
                    columns.add_column(oid, i32::from(number));
                }
                if let Some(filter) = &table.filter {
                    let relation = self.relation_object(oid)?.clone();
                    self.expressions().collect(
                        filter,
                        ColumnScope::Relation(oid, &relation),
                        &mut columns,
                    )?;
                }
                self.recorder
                    .record_references(member, columns, DependencyKind::Normal);
            }
        }
        Ok(())
    }
}
