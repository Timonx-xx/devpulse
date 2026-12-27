import type { StoreScanReport } from "../api";

export const isBlocked = (report: StoreScanReport) => report.findings.some((finding) => finding.severity === "block");

export function ScanResult({ report }: { report: StoreScanReport }) {
  const blocked = isBlocked(report);
  return (
    <section aria-label="安全扫描结果" className="field">
      <strong>{blocked ? "安全扫描已拦截" : report.findings.length ? "安全扫描有警告" : "安全扫描未发现风险"}</strong>
      {report.findings.length > 0 && (
        <ul>
          {report.findings.map(({ severity, location, code, message }) => (
            <li key={`${location}/${code}`}>{severity === "block" ? "拦截" : "警告"} · {location} · {message}</li>
          ))}
        </ul>
      )}
      {blocked && <span className="muted small">请返回修改，重新扫描后再发布。</span>}
    </section>
  );
}
