# Result charts

Run a query, then open **Chart** below the editor. Changing a chart only changes
the view of that result: it doesn't rerun the query or edit rows. Bar, line, area,
scatter and pie have the existing X/Y, series and aggregate controls.

## Distributions

- **Histogram**: pick a numeric **Value** and **Bins** (Auto, 10, 20, 40, 80).
  Auto uses the square root of the available value count, rounded up and capped
  at 64. Bins are equal-width on the numeric axis, start at the minimum, and
  include the lower edge; only the last bin includes its upper edge too.
  Constant data is one bin. Hover a bin to see its interval, count and share
  of usable rows. Tooltips use rounded display labels; copied JSON retains full
  numeric boundaries. Empty bins have no bar. One numeric column on its own defaults
  to a histogram.
- **Box plot**: choose a numeric **Value** and optionally a **Group** column.
  The horizontal line is the median; the box is the middle 50%. Whiskers use the
  extreme observed values within 1.5 interquartile ranges of each quartile.
  Quartiles interpolate over ranks like SQL `PERCENTILE_CONT` (type 7).
  Outliers are counted in the readout, not drawn as points; coordinates do
  not convey the extremes. More than 32 groups gives a prompt to filter or
  regroup in SQL, rather than silently dropping groups.
- Both modes offer **Copy summary JSON**. This copies the plotted bins or
  box statistics and scope notes, not the raw result set. The values on the axes
  are floating-point, not exact arbitrary-precision decimals. The charts exclude
  missing/non-finite values and report result truncation or their 500,000-row
  backstop. For keyboard inspection, click the plot, press **6** or **7** to
  switch distribution modes, and use the arrow keys to move the readout.

## Try it with SQLite

Run this in a SQLite console, choose **Chart → Box plot** and set **Group** to
`region`. Or choose **Histogram** to see the overall distribution.

```sql
WITH RECURSIVE sample(n) AS (
  SELECT 1 UNION ALL SELECT n + 1 FROM sample WHERE n < 500
)
SELECT
  CASE n % 3 WHEN 0 THEN 'North' WHEN 1 THEN 'Central' ELSE 'South' END AS region,
  round(24.0 + 7.5 * (n % 3) + (n * 13 % 29) / 3.0 +
        CASE WHEN n % 47 = 0 THEN 20.0 ELSE 0 END, 2) AS latency_ms
FROM sample;
```
