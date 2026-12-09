//! Streams the rows of a query on MySQL, as SQL literals.

use std::time::Instant;

use anyhow::Result;
use mysql_async::consts::ColumnType;
use mysql_async::{Row, Value};

use super::errors::UnexpectedValue;
use crate::db::Dialect;
use crate::db::source::{Queried, RowSink, Source};
use crate::report::{AtExt, Purpose, Step};
use crate::sql::{self, Kind};

pub(crate) async fn mysql_rows<S: RowSink>(
    source: &Source,
    pool: &super::Pool,
    table: &str,
    query: &[u8],
    connected: impl FnOnce(),
    start: impl FnOnce(&[String], &[Kind]) -> Result<S>,
) -> Result<Queried<S>> {
    use futures_util::StreamExt;
    use mysql_async::prelude::Queryable;

    let asked = Instant::now();
    let mut connection = pool.get().await.at(|| {
        source.at(Step::Connecting(Purpose::Reading {
            table: table.to_string(),
        }))
    })?;
    let waited = asked.elapsed();
    connected();
    let reading = || {
        source.at(Step::Reading {
            table: table.to_string(),
        })
    };
    let mut result = connection.query_iter(query).await.at(reading)?;
    let Some(mut stream) = result.stream::<Row>().await.at(reading)? else {
        return Ok(Queried { sink: None, waited });
    };

    let columns = stream.columns();
    let names: Vec<String> = columns
        .iter()
        .map(|column| column.name_str().into_owned())
        .collect();
    let kinds: Vec<Kind> = columns
        .iter()
        .map(|column| column_kind(column.column_type(), column.character_set()))
        .collect();
    let mut sink = start(&names, &kinds)?;

    while let Some(row) = stream.next().await {
        let row = row.at(reading)?;
        let mut literals = Vec::with_capacity(kinds.len());
        for (index, kind) in kinds.iter().enumerate() {
            let value = match row.as_ref(index) {
                Some(Value::NULL) | None => None,
                Some(Value::Bytes(bytes)) => Some(bytes.as_slice()),
                Some(
                    other @ (Value::Int(_)
                    | Value::UInt(_)
                    | Value::Float(_)
                    | Value::Double(_)
                    | Value::Date(..)
                    | Value::Time(..)),
                ) => return Err(UnexpectedValue::new(other, table, &names[index]).into()),
            };
            literals.push(sql::literal(Dialect::MySql, *kind, value));
        }
        sink.push(literals).await?;
    }
    Ok(Queried {
        sink: Some(sink),
        waited,
    })
}

/// The binary character set id, used by BLOB, BINARY and VARBINARY columns.
const BINARY_CHARSET: u16 = 63;

/// Picks how to write the values of a MySQL column with this type and character set.
#[must_use]
fn column_kind(column_type: ColumnType, charset: u16) -> Kind {
    use ColumnType::*;
    match column_type {
        MYSQL_TYPE_TINY
        | MYSQL_TYPE_SHORT
        | MYSQL_TYPE_LONG
        | MYSQL_TYPE_INT24
        | MYSQL_TYPE_LONGLONG
        | MYSQL_TYPE_FLOAT
        | MYSQL_TYPE_DOUBLE
        | MYSQL_TYPE_DECIMAL
        | MYSQL_TYPE_NEWDECIMAL
        | MYSQL_TYPE_YEAR => Kind::Number,
        MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY => Kind::Binary,
        // These report the binary charset but are written as text.
        MYSQL_TYPE_DATE
        | MYSQL_TYPE_NEWDATE
        | MYSQL_TYPE_TIME
        | MYSQL_TYPE_TIME2
        | MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_DATETIME2
        | MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_TIMESTAMP2
        | MYSQL_TYPE_JSON => Kind::Text,
        MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_STRING
        | MYSQL_TYPE_ENUM
        | MYSQL_TYPE_SET
        | MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VECTOR
        | MYSQL_TYPE_TYPED_ARRAY
        | MYSQL_TYPE_NULL
        | MYSQL_TYPE_UNKNOWN => {
            if charset == BINARY_CHARSET {
                Kind::Binary
            } else {
                Kind::Text
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_kinds() {
        assert_eq!(
            column_kind(ColumnType::MYSQL_TYPE_LONGLONG, 63),
            Kind::Number
        );
        assert_eq!(
            column_kind(ColumnType::MYSQL_TYPE_NEWDECIMAL, 63),
            Kind::Number
        );
        assert_eq!(column_kind(ColumnType::MYSQL_TYPE_DATETIME, 63), Kind::Text);
        assert_eq!(column_kind(ColumnType::MYSQL_TYPE_JSON, 63), Kind::Text);
        assert_eq!(
            column_kind(ColumnType::MYSQL_TYPE_VAR_STRING, 255),
            Kind::Text
        );
        assert_eq!(
            column_kind(ColumnType::MYSQL_TYPE_VAR_STRING, 63),
            Kind::Binary
        );
        assert_eq!(column_kind(ColumnType::MYSQL_TYPE_BLOB, 63), Kind::Binary);
        assert_eq!(column_kind(ColumnType::MYSQL_TYPE_BIT, 63), Kind::Binary);
    }
}
