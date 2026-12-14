use sqlez::{connection::Connection, statement::Statement};
use sqlez_macros::sql;

#[test]
fn nested_groups_preserve_precedence_and_parameters() -> sqlez::anyhow::Result<()> {
    let connection = Connection::open_memory(None);
    let mut statement = Statement::prepare(&connection, sql!(SELECT ((? + 2) * 3)))?;
    assert_eq!(statement.parameter_count(), 1);
    statement.bind_int(1, 5)?;
    assert_eq!(statement.row::<i32>()?, 21);
    Ok(())
}
