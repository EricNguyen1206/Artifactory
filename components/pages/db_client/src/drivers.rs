pub mod mongo;
#[cfg(feature = "oracle")]
pub mod oracle;
pub mod redis;
pub mod s3;
pub mod sql;

use std::sync::Arc;

use anyhow::Result;

use crate::connection::{ConnectionConfig, DatabaseKind};
use crate::driver::DatabaseDriver;

pub async fn connect(config: &ConnectionConfig) -> Result<Arc<dyn DatabaseDriver>> {
    match config.kind {
        DatabaseKind::Postgres => {
            let driver = sql::SqlDriver::connect_postgres(config).await?;
            Ok(Arc::new(driver))
        }
        DatabaseKind::MySql => {
            let driver = sql::SqlDriver::connect_mysql(config).await?;
            Ok(Arc::new(driver))
        }
        DatabaseKind::S3 => {
            let driver = s3::S3Driver::new(config)?;
            driver.test_connection().await?;
            Ok(Arc::new(driver))
        }
        DatabaseKind::Redis => {
            let driver = redis::RedisDriver::connect(config).await?;
            Ok(Arc::new(driver))
        }
        DatabaseKind::MongoDb => {
            let driver = mongo::MongoDriver::connect(config).await?;
            Ok(Arc::new(driver))
        }
        DatabaseKind::Oracle => {
            #[cfg(feature = "oracle")]
            {
                let driver = oracle::OracleDriver::connect(config).await?;
                Ok(Arc::new(driver))
            }
            #[cfg(not(feature = "oracle"))]
            {
                anyhow::bail!(
                    "Oracle support is disabled (enable the `oracle` feature of `db_client`)."
                )
            }
        }
    }
}
