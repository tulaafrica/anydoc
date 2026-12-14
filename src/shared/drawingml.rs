//! Textual extraction of DrawingML rich objects shared by DOCX and PPTX:
//! charts (title, axis titles, cached series data) and SmartArt diagram
//! data (text points).

use crate::model::{Block, Chart, ChartKind, ChartSeries, Inline, List, ListItem};
use crate::package::xml::{Element, ns};
use crate::shared::text::clean_text;

/// A chart part as a single [`Block::Chart`] carrying the cached data in
/// typed form. Markdown renders it through [`Chart::fallback_blocks`] (bold
/// title paragraph plus a categories x series table), so text output is
/// unchanged; drawing renderers get kind, categories and numeric series.
pub fn chart_blocks(root: &Element) -> Vec<Block> {
    let title = root
        .first_descendant(ns::CHART, "title")
        .map(|t| clean_text(&drawing_text(t)))
        .filter(|t| !t.trim().is_empty());
    let mut categories: Vec<String> = Vec::new();
    let mut series: Vec<ChartSeries> = Vec::new();
    for ser in root.descendants(ns::CHART, "ser") {
        // Cached display strings only; `c:f` formula references are not text.
        let name = ser
            .find(ns::CHART, "tx")
            .and_then(|t| t.first_descendant(ns::CHART, "v"))
            .map(|v| clean_text(&v.text()))
            .unwrap_or_default();
        let cats: Vec<String> = ser
            .find(ns::CHART, "cat")
            .map(|c| c.descendants(ns::CHART, "v").map(|v| clean_text(&v.text())).collect())
            .unwrap_or_default();
        if categories.is_empty() {
            categories = cats;
        }
        // Cached points with the number format Excel labels them with: the
        // cache's own `formatCode`, or a point's override.
        let val = ser.find(ns::CHART, "val");
        let code = val
            .and_then(|v| v.first_descendant(ns::CHART, "formatCode"))
            .map(|c| c.text())
            .unwrap_or_default();
        let mut labels: Vec<String> = Vec::new();
        let mut values: Vec<Option<f64>> = Vec::new();
        for pt in
            val.map(|v| v.descendants(ns::CHART, "pt").collect::<Vec<_>>()).unwrap_or_default()
        {
            let Some(v) = pt.find(ns::CHART, "v") else { continue };
            let cached = clean_text(&v.text());
            let value = cached.trim().parse::<f64>().ok();
            let point_code =
                pt.attr(ns::CHART, "formatCode").map(str::to_string).unwrap_or(code.clone());
            let label = match value {
                Some(n) if !point_code.is_empty() => {
                    crate::formats::sheet::format_chart_number(&point_code, n).unwrap_or(cached)
                }
                _ => cached,
            };
            labels.push(label);
            values.push(value);
        }
        series.push(ChartSeries { name, labels, values });
    }
    // An automatic title (`c:title` with no text of its own, not deleted) on
    // a one-series chart is that series' name, as Excel draws it.
    let title = title.or_else(|| {
        let auto = root.first_descendant(ns::CHART, "title").is_some()
            && !root
                .first_descendant(ns::CHART, "autoTitleDeleted")
                .is_some_and(|d| matches!(d.attr(ns::CHART, "val"), Some("1" | "true")));
        (auto && series.len() == 1 && !series[0].name.trim().is_empty())
            .then(|| series[0].name.trim().to_string())
    });
    let axis_title = root
        .first_descendant(ns::CHART, "catAx")
        .and_then(|ax| ax.find(ns::CHART, "title"))
        .map(|t| clean_text(&drawing_text(t)))
        .unwrap_or_default();
    let chart = Chart { kind: chart_kind(root), title, axis_title, categories, series };
    if chart.is_empty() { Vec::new() } else { vec![Block::Chart(chart)] }
}

/// The plot kind, read from the first recognized plot element in the plot
/// area. A combo chart reports its first plot; 3-D variants collapse onto
/// their flat kind.
fn chart_kind(root: &Element) -> ChartKind {
    let Some(plot_area) = root.first_descendant(ns::CHART, "plotArea") else {
        return ChartKind::Other;
    };
    for child in plot_area.child_elems() {
        let kind = match child.local.as_str() {
            "barChart" | "bar3DChart" => ChartKind::Bar,
            "lineChart" | "line3DChart" | "stockChart" => ChartKind::Line,
            "areaChart" | "area3DChart" => ChartKind::Area,
            "pieChart" | "pie3DChart" | "ofPieChart" => ChartKind::Pie,
            "doughnutChart" => ChartKind::Doughnut,
            "scatterChart" | "bubbleChart" => ChartKind::Scatter,
            "radarChart" => ChartKind::Radar,
            "surface3DChart" | "surfaceChart" => ChartKind::Other,
            _ => continue,
        };
        return kind;
    }
    ChartKind::Other
}

/// A SmartArt data part as a bullet list of its text points in order.
pub fn diagram_blocks(root: &Element) -> Vec<Block> {
    let items: Vec<ListItem> = root
        .descendants(ns::DGM, "pt")
        .filter_map(|pt| {
            let text = clean_text(&pt.find(ns::DGM, "t")?.text());
            if text.trim().is_empty() {
                return None;
            }
            Some(ListItem {
                blocks: vec![Block::Paragraph(vec![Inline::plain(text)])],
                marker_label: None,
            })
        })
        .collect();
    if items.is_empty() {
        return Vec::new();
    }
    vec![Block::List(List { marker: crate::model::MarkerKind::Bullet, start: 1, items })]
}

/// Text runs inside DrawingML rich text (`a:p`/`a:r`/`a:t`), joined.
pub fn drawing_text(elem: &Element) -> String {
    let mut parts: Vec<String> = Vec::new();
    for p in elem.descendants(ns::A, "p") {
        let text = p.text();
        if !text.trim().is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() { elem.text() } else { parts.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::xml::parse_xml;

    fn chart(title: &str, cache: &str) -> Chart {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart>{title}<c:autoTitleDeleted val="0"/><c:plotArea><c:pieChart><c:ser><c:tx><c:strRef><c:strCache><c:pt idx="0"><c:v>TARGET %</c:v></c:pt></c:strCache></c:strRef></c:tx><c:cat><c:strCache><c:pt idx="0"><c:v>JOHN</c:v></c:pt><c:pt idx="1"><c:v>MULI</c:v></c:pt></c:strCache></c:cat><c:val><c:numRef>{cache}</c:numRef></c:val></c:ser></c:pieChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let root = parse_xml(xml.as_bytes()).unwrap();
        match chart_blocks(&root).pop() {
            Some(Block::Chart(c)) => c,
            other => panic!("expected a chart, got {other:?}"),
        }
    }

    #[test]
    fn labels_take_the_cache_number_format_and_a_point_override() {
        let c = chart(
            "",
            r##"<c:numCache><c:formatCode>0.0%</c:formatCode><c:pt idx="0"><c:v>2.26328</c:v></c:pt><c:pt idx="1" formatCode="#,##0"><c:v>1459.4</c:v></c:pt></c:numCache>"##,
        );
        assert_eq!(c.series[0].labels, vec!["226.3%", "1,459"]);
        assert_eq!(c.series[0].values, vec![Some(2.26328), Some(1459.4)]);
    }

    #[test]
    fn an_automatic_title_on_one_series_is_the_series_name() {
        let cache = r#"<c:numCache><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt></c:numCache>"#;
        assert_eq!(
            chart("<c:title><c:overlay val=\"0\"/></c:title>", cache).title.as_deref(),
            Some("TARGET %")
        );
        // No title element at all: Excel draws none.
        assert_eq!(chart("", cache).title, None);
        // Unformatted caches keep their text.
        assert_eq!(chart("", cache).series[0].labels, vec!["1", "2"]);
    }
}
