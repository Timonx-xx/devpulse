const KNOWN = ["GET", "POST", "PUT", "DELETE", "PATCH"];

/** HTTP 方法色标：GET 绿 / POST 蓝 / PUT 橙 / DELETE 红 / PATCH 紫，其余灰。 */
export function MethodTag({ method }: { method: string }) {
  return <span className={"mtd" + (KNOWN.includes(method) ? ` mtd-${method.toLowerCase()}` : "")}>{method}</span>;
}
