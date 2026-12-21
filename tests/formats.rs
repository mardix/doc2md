//! Document conversion details: spreadsheet number formats, merged cells, Word notes, and
//! the CSV, JSON, email and RTF readers, `table_format`, and tables in chunks.

mod common;
use common::*;
use serde_json::{Value, json};

async fn convert(s: &TestServer, name: &str, bytes: &[u8]) -> Value {
    convert_with(s, name, bytes, json!({})).await
}

async fn convert_with(s: &TestServer, name: &str, bytes: &[u8], extra: Value) -> Value {
    let p = s.write(name, bytes);
    let mut opts = json!({"title_method": "local", "summary_method": "local", "detect_language": false, "gen_search": false});
    opts.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let (st, v) = s.convert_sync(&p, opts).await;
    assert_eq!(st, 200, "{v}");
    v["data"].clone()
}

#[tokio::test]
async fn xlsx_number_formats() {
    let s = server().await;
    let r = convert(&s, "f.xlsx", &fixtures::xlsx_formats(false)).await;
    let c = r["content"].as_str().unwrap();
    assert!(c.contains("| 2026-03-15 | 2026-03-16 | 12.50% | $1,234.50 | 16:30 | 0.3 |"), "{c}");
    assert!(c.contains("| Merged note |  | 100.00% |"), "merged cells keep their columns: {c}");
    // The 1904 date system (old Mac workbooks) shifts serials by 1462 days.
    let r = convert(&s, "g.xlsx", &fixtures::xlsx_formats(true)).await;
    assert!(r["content"].as_str().unwrap().contains("| 2030-03-16 | 2030-03-17 |"), "{}", r["content"]);
}

#[tokio::test]
async fn docx_merged_cells_and_notes() {
    let s = server().await;
    let r = convert(&s, "n.docx", &fixtures::docx_merged_and_notes()).await;
    let c = r["content"].as_str().unwrap();
    assert!(c.contains("Revenue grew[^1] as forecast[^2]."), "{c}");
    assert!(c.contains("[^1]: Source: annual filing.\n[^2]: Audited in March.\n"), "{c}");
    assert!(
        c.contains("| Region | 2025 |  | Notes |\n| --- | --- | --- | --- |\n| North | H1 | H2 | ok |\n|  | 10 | 20 | late |"),
        "a cell spanning two columns keeps Notes under its header: {c}"
    );
}

#[tokio::test]
async fn csv_email_and_rtf() {
    let s = server().await;
    let r = convert(&s, "people.csv", &fixtures::csv()).await;
    assert_eq!(r["format"], "csv", "{r}");
    assert_eq!(
        r["content"],
        "**Row 1**\n- name: Ana\n- city: Paris; France\n- amount: 1,5\n\n**Row 2**\n- name: Bo\n- city: Oslo\n- amount: 2\n"
    );
    // The option is part of the cache key, and so is the format: same bytes, other name.
    let r = convert_with(&s, "people.csv", &fixtures::csv(), json!({"table_format": "table"})).await;
    assert_eq!(r["content"], "| name | city | amount |\n| --- | --- | --- |\n| Ana | Paris; France | 1,5 |\n| Bo | Oslo | 2 |\n");
    let r = convert(&s, "people.txt", &fixtures::csv()).await;
    assert_eq!((r["format"].as_str(), r["cache_hit"].as_bool()), (Some("text"), Some(false)), "{r}");
    assert!(r["content"].as_str().unwrap().starts_with("name;city;amount"), "{r}");

    let r = convert(&s, "message.eml", &fixtures::eml()).await;
    assert_eq!(r["format"], "eml", "{r}");
    assert_eq!(r["title"], "Launch plan ✈");
    let c = r["content"].as_str().unwrap();
    assert!(c.contains("**From:** Ana &lt;ana@example.com&gt;"), "{c}");
    assert!(c.contains("## Timeline") && c.contains("We launch on **Monday**."), "the HTML version is used: {c}");
    assert!(c.contains("- plan.pdf (application/pdf, 9 bytes)"), "{c}");
    // Detected without the .eml name too.
    let r = convert(&s, "message", &fixtures::eml()).await;
    assert_eq!(r["format"], "eml", "{r}");

    let r = convert(&s, "memo.rtf", &fixtures::rtf()).await;
    assert_eq!(r["format"], "rtf", "{r}");
    assert_eq!(r["title"], "Memo");
    assert_eq!(r["content"], "Dear team, the **budget** was approved.\n\n| Item | Cost |\n| --- | --- |\n| Café | 12 |\n\nThanks.\n");
}

#[tokio::test]
async fn json_documents() {
    let s = server().await;
    let src =
        br#"{"report": "R-1", "orders": [{"id": 900719925474099312345, "customer": {"name": "Ana"}, "price": 89.90}], "warnings": []}"#;
    // Without a .json name, as an API would return it.
    let r = convert(&s, "orders", src).await;
    assert_eq!(r["format"], "json", "{r}");
    assert_eq!(
        r["content"],
        "- report: R-1\n\n## orders\n\n**Row 1**\n- id: 900719925474099312345\n- customer:\n  - name: Ana\n- price: 89.90\n\n## warnings\n\n(empty list)\n"
    );
    let lines = b"{\"a\": 1, \"b\": \"x\"}\n{\"a\": 2}\n";
    let r = convert(&s, "rows.jsonl", lines).await;
    assert_eq!(r["content"], "**Row 1**\n- a: 1\n- b: x\n\n**Row 2**\n- a: 2\n");
    let r = convert_with(&s, "rows.jsonl", lines, json!({"table_format": "table"})).await;
    assert_eq!(r["content"], "| a | b |\n| --- | --- |\n| 1 | x |\n| 2 |  |\n");
    let r = convert(&s, "bad.json", b"{\"a\": oops}").await;
    assert_eq!(r["content"], "{\"a\": oops}\n");
    assert!(r["warnings"].to_string().contains("not valid JSON"), "{r}");
}

#[tokio::test]
async fn spreadsheets_as_records() {
    let s = server().await;
    let records = json!({"table_format": "records"});
    let r = convert_with(&s, "f.xlsx", &fixtures::xlsx_formats(false), records.clone()).await;
    let c = r["content"].as_str().unwrap();
    assert!(c.contains("**Row 1**\n- Ordered: 2026-03-15\n- Shipped: 2026-03-16\n- Discount: 12.50%\n"), "{c}");
    assert!(c.contains("**Row 2**\n- Ordered: Merged note\n- Discount: 100.00%\n"), "{c}");
    // A sheet with only one row stays a table.
    let r = convert_with(&s, "g.xlsx", &fixtures::xlsx(1), records.clone()).await;
    assert!(r["content"].as_str().unwrap().contains("|  | Only B |"), "{}", r["content"]);
    #[cfg(feature = "odf-epub")]
    {
        let r = convert_with(&s, "b.ods", &fixtures::ods(), records).await;
        assert_eq!(r["content"], "## Budget\n\n**Row 1**\n- Item: Paper\n- Cost: 3\n");
    }
}

#[tokio::test]
async fn chunks_of_a_long_sheet_repeat_the_header() {
    let s = server().await;
    let r = convert_with(&s, "long.xlsx", &fixtures::xlsx(500), json!({"gen_chunks": true, "chunk_size": 200})).await;
    assert_eq!(r["content"].as_str().unwrap().matches("| Region |").count(), 1, "the document itself has one header");
    let sales: Vec<&str> =
        r["chunks"].as_array().unwrap().iter().map(|c| c["content"].as_str().unwrap()).filter(|c| c.contains("| North East |")).collect();
    assert!(sales.len() > 5, "{}", sales.len());
    assert!(sales.iter().all(|c| c.contains("| Region | Revenue | Total |\n| --- | --- | --- |\n| North East |")), "{sales:?}");
}

#[tokio::test]
async fn docx_text_boxes_keep_the_paragraph_around_them() {
    let s = server().await;
    let r = convert(&s, "boxes.docx", &fixtures::docx_text_boxes()).await;
    assert_eq!(
        r["content"],
        "**Before the box.** After it.\n\nBox one.\n\nBox two.\n\nNext paragraph.\n\n\
         | Wide<br>Outer<br><br>Inner<br> /  / <br>k / v |  | Last |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n\nShown instead.\n"
    );
}
