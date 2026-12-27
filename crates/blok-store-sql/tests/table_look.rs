//! The rows of the app's tables as Studio reads them (BLOK-452), on each database there is.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use blok_engine::table_look::{
    AppTable, CODE_TABLE_BAD_VALUE, CODE_TABLE_TOO_SLOW, ColumnKind, FilterOp, NameOf, TableFilter,
    TableLook, TablePage,
};
use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{ScratchDatabase, SqlStore};

const LONG: Duration = Duration::from_secs(20);

struct Base {
    store: SqlStore,
    scratch: Option<ScratchDatabase>,
    dir: Option<std::path::PathBuf>,
    postgres: bool,
}

impl Base {
    async fn each(name: &str) -> Vec<Self> {
        let dir = std::env::temp_dir().join(format!("blok-look-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.join("d.sqlite").display());
        let mut all = vec![Self {
            store: SqlStore::connect(&url).await.unwrap(),
            scratch: None,
            dir: Some(dir),
            postgres: false,
        }];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            let scratch =
                ScratchDatabase::create(&url, &format!("look_{name}_{}", std::process::id()))
                    .await
                    .unwrap();
            all.push(Self {
                store: SqlStore::connect(scratch.url()).await.unwrap(),
                scratch: Some(scratch),
                dir: None,
                postgres: true,
            });
        }
        all
    }

    async fn run(&self, sql: &str) {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        self.store.run(&[statement]).await.unwrap();
    }

    async fn table(&self, name: &str) -> AppTable {
        let all = self.store.tables().await.unwrap();
        all.into_iter().find(|table| table.name == name).unwrap()
    }

    async fn done(self) {
        self.store.close().await;
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
        if let Some(dir) = self.dir {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

fn page(table: &AppTable) -> TablePage {
    TablePage {
        table: table.name.clone(),
        columns: table.columns.clone(),
        names: Vec::new(),
        filters: Vec::new(),
        order: vec![("id".to_owned(), true)],
        from: 0,
        limit: 10,
        most: 20,
    }
}

fn filter(table: &AppTable, column: &str, op: FilterOp, value: &str) -> TableFilter {
    TableFilter {
        column: table.column(column).unwrap().clone(),
        op,
        value: value.to_owned(),
    }
}

async fn shop(base: &Base) {
    let (json, time) = if base.postgres {
        ("jsonb", "timestamptz")
    } else {
        ("json", "timestamp")
    };
    base.run("CREATE TABLE clients (id bigint PRIMARY KEY, name text NOT NULL)")
        .await;
    base.run(&format!(
        "CREATE TABLE \"my orders\" (id bigint PRIMARY KEY, client_id bigint REFERENCES clients(id), \
         state varchar(8) NOT NULL, note text, total numeric(20,2), paid boolean, made {time}, \
         doc {json}, file {})",
        if base.postgres { "bytea" } else { "blob" }
    ))
    .await;
    base.run("INSERT INTO clients VALUES (1, 'Ana'), (2, 'Bia')")
        .await;
    base.run(
        "INSERT INTO \"my orders\" VALUES \
         (1, 1, 'paid', '100% _sure_', 12.50, true, '2026-12-27 10:00:00', '{\"a\":\"0123456789012345678901234\"}', NULL), \
         (2, 2, 'open', NULL, 9007199254740993, false, NULL, NULL, NULL), \
         (3, NULL, 'paid', '{\"password\":\"x\"}', 3, NULL, NULL, NULL, NULL)",
    )
    .await;
}

#[tokio::test]
async fn a_table_says_its_columns_and_where_they_point() {
    use ColumnKind::{Bool, Bytes, Json, Number, Text, Time};

    for base in Base::each("shape").await {
        shop(&base).await;
        let orders = base.table("my orders").await;
        let kinds: Vec<_> = orders.columns.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [Number, Number, Text, Text, Number, Bool, Time, Json, Bytes]
        );
        let id = orders.column("id").unwrap();
        assert!(id.key && !id.nullable);
        let client = orders.column("client_id").unwrap();
        let to = ("clients".to_owned(), "id".to_owned());
        assert_eq!((client.key, client.nullable), (false, true));
        assert_eq!(client.points_to, Some(to));
        base.done().await;
    }
}

#[tokio::test]
async fn a_page_reads_every_type_as_text_and_names_what_it_points_to() {
    for base in Base::each("page").await {
        shop(&base).await;
        let orders = base.table("my orders").await;
        let mut page = page(&orders);
        page.names = vec![NameOf {
            column: "client_id".into(),
            table: "clients".into(),
            at: "id".into(),
            named: "name".into(),
        }];
        let rows = base.store.rows(&page, LONG).await.unwrap();
        assert_eq!(rows.len(), 3);
        let cell = |row: usize, column: usize| rows[row][column].as_deref();
        assert_eq!((cell(0, 0), cell(0, 9)), (Some("3"), None));
        // Past what a JSON number holds: exact, because it goes as text.
        if base.postgres {
            assert_eq!(cell(1, 4), Some("9007199254740993.00"));
        }
        assert_eq!((cell(1, 5), cell(2, 5)), (Some("false"), Some("true")));
        assert_eq!((cell(1, 9), cell(2, 9)), (Some("Bia"), Some("Ana")));
        // A JSON comes whole, though it is longer than the cut.
        assert!(cell(2, 7).unwrap().ends_with("1234\"}"), "{:?}", cell(2, 7));
        base.done().await;
    }
}

#[tokio::test]
async fn a_filter_finds_what_it_says_and_never_reads_inside_a_json() {
    use FilterOp::{Contains, Empty, Filled, Is, IsNot, Over, Under};

    for base in Base::each("filter").await {
        shop(&base).await;
        let orders = base.table("my orders").await;
        let found = async |column: &str, op: FilterOp, value: &str| {
            let mut page = page(&orders);
            page.filters = vec![filter(&orders, column, op, value)];
            let rows = base.store.rows(&page, LONG).await?;
            let ids = rows.into_iter().map(|row| row[0].clone().unwrap());
            Ok::<_, blok_domain::BlokError>(ids.collect::<Vec<_>>().join(" "))
        };
        for (column, op, value, want) in [
            ("state", Is, "paid", "3 1"),
            // Longer than the column: nothing, not what its first letters are.
            ("state", Is, "paid and more", ""),
            ("state", IsNot, "paid", "2"),
            ("client_id", IsNot, "1", "3 2"),
            ("note", Contains, "0% _S", "1"),
            ("note", Contains, "password", ""),
            ("note", Is, "'; DROP TABLE clients; --", ""),
            ("note", Empty, "", "2"),
            ("note", Filled, "", "3 1"),
            ("total", Over, "3", "2 1"),
            ("total", Under, "12.5", "3"),
            ("paid", Is, "true", "1"),
            ("made", Over, "2026-12-27 09:00:00", "1"),
        ] {
            let ids = found(column, op, value).await.unwrap();
            assert_eq!(
                ids, want,
                "{column} {op:?} {value}, postgres: {}",
                base.postgres
            );
        }
        if base.postgres {
            let err = found("total", Is, "abc").await.unwrap_err();
            assert_eq!(err.code, CODE_TABLE_BAD_VALUE);
        }
        let paid = [filter(&orders, "state", Is, "paid")];
        let count = async |most| {
            base.store
                .count(&orders.name, &paid, most, LONG)
                .await
                .unwrap()
        };
        assert_eq!((count(10).await, count(1).await), (2, 1));
        base.done().await;
    }
}

#[tokio::test]
async fn a_slow_question_is_stopped_and_the_app_goes_on() {
    for base in Base::each("slow").await {
        base.run("CREATE TABLE many (id bigint PRIMARY KEY, word text)")
            .await;
        base.run(
            "INSERT INTO many WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
             WHERE i < 300000) SELECT i, 'word ' || i FROM n",
        )
        .await;
        let many = base.table("many").await;
        let mut page = page(&many);
        page.filters = vec![filter(&many, "word", FilterOp::Contains, "nothing like it"); 8];
        let short = Duration::from_millis(5);
        let err = base.store.rows(&page, short).await.unwrap_err();
        assert_eq!(err.code, CODE_TABLE_TOO_SLOW, "{err:?}");
        // The connection it ran on is good for the next one.
        assert_eq!(base.store.count("many", &[], 5, LONG).await.unwrap(), 5);
        base.run("INSERT INTO many VALUES (0, 'more')").await;
        base.done().await;
    }
}

/// A second statement would tell what it read by the error it makes, or never end (BLOK-692).
#[tokio::test]
async fn a_query_that_is_checked_never_runs() {
    for base in Base::each("checked").await {
        let run = if base.postgres {
            "SELECT 1; SELECT 'x'::text::int"
        } else {
            "SELECT 1; SELECT json('{')"
        };
        let said = base.store.refuses(run).await.unwrap();
        let said = said.map(|refused| refused.message).unwrap_or_default();
        assert!(
            !said.contains("malformed") && !said.contains("invalid input"),
            "{said}"
        );
        let fine = base.store.refuses("SELECT 1").await.unwrap();
        assert!(fine.is_none());
        base.done().await;
    }
}
