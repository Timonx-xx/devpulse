// 按 src/api.ts 的 invoke<T> 返回类型生成演示数据，只供截图工具使用，不进正式产物。
import ts from "typescript";

export function buildFixtures(now) {
const prog=ts.createProgram(["src/api.ts"],{target:99,module:99,moduleResolution:100,jsx:4,strict:true,skipLibCheck:true,types:[]});
const ck=prog.getTypeChecker(); const sf=prog.getSourceFile("src/api.ts"); const out={};
const CN={title:["支付回调超时缺少幂等重试","订单导出超过 10 万行偶发空列","结算对账脚本并发分页优化"],name:["支付网关","核心风控","运营后台"],body:["请按 order_no + event_id 做幂等去重，重试超时控制在 15 秒内。"],description:["按环境分支归档接口与约束"],summary:["补齐幂等键校验并补充回归单测"],branch:["fix/pay-idempotent","dp/export-empty-col","main"],path:["src/callback.rs","docs/api/pay.md","crates/core/lib.rs"]};
function str(k,i){const l=k.toLowerCase();for(const c of Object.keys(CN))if(l===c||l.endsWith("_"+c))return CN[c][i%CN[c].length];
 if(/id$/.test(l))return k+"-"+i;if(/url/.test(l))return"https://example.com/x";if(/(sha|hash|commit)/.test(l))return"1dc6d8f0a1b2c3d4";if(/(dir|root)/.test(l))return"D:\\devpulse\\data";if(/version/.test(l))return"0.2.112";if(/(author|user|member|reporter)/.test(l))return"林舟";return"示例"+(i+1)}
function num(k,i){const l=k.toLowerCase();if(/(_at|time|ts|date)$/.test(l))return now-(i+1)*5400e3;if(/(percent|ratio|pct)/.test(l))return 42;if(/bytes/.test(l))return 3.2e8;return 3+i*4}
function gen(t,k,i,d,seen){ if(d>7)return null;
 if(t.flags&ts.TypeFlags.Any||t.flags&ts.TypeFlags.Unknown)return null;
 if(t.isUnion()){const ts2=t.types.filter(x=>!(x.flags&(ts.TypeFlags.Null|ts.TypeFlags.Undefined)));if(!ts2.length)return null;if(ts2.every(x=>x.flags&ts.TypeFlags.BooleanLiteral))return true;return gen(ts2[i%ts2.length],k,i,d,seen)}
 if(t.isStringLiteral()||t.isNumberLiteral())return t.value;
 if(t.flags&ts.TypeFlags.BooleanLiteral)return t.intrinsicName==="true";
 if(t.flags&ts.TypeFlags.Boolean)return !/(error|fail|disabled|expired|stale|revoked)/.test(k);
 if(t.flags&ts.TypeFlags.StringLike)return str(k,i); if(t.flags&ts.TypeFlags.NumberLike)return num(k,i);
 if(t.flags&(ts.TypeFlags.Void|ts.TypeFlags.Null|ts.TypeFlags.Undefined))return null;
 if(t.isIntersection())return Object.assign({},...t.types.map(x=>gen(x,k,i,d+1,seen)));
 if(ck.isTupleType(t))return ck.getTypeArguments(t).map((x,j)=>gen(x,k,j,d+1,seen));
 if(ck.isArrayType(t)){const a=ck.getTypeArguments(t)[0];if(seen.includes(a))return[];return[0,1,2].map(j=>gen(a,k,j,d+1,seen))}
 const n=t.symbol?.name; if(t.flags&ts.TypeFlags.Object){ if(seen.includes(t))return null;const s=[...seen,t];const o={};
  for(const p of t.getProperties()){const pt=ck.getTypeOfSymbolAtLocation(p,sf);let v=gen(pt,p.name,i,d+1,s);
   if(/(error|failure|warning|conflict)/.test(p.name)&&!Array.isArray(v)&&(pt.isUnion()||p.flags&ts.SymbolFlags.Optional))v=null; o[p.name]=v}
  return o}
 return null}
(function w(n){if(ts.isCallExpression(n)&&n.expression.getText(sf)==="invoke"&&n.arguments[0]&&ts.isStringLiteral(n.arguments[0])&&n.typeArguments){try{out[n.arguments[0].text]=gen(ck.getTypeFromTypeNode(n.typeArguments[0]),"",0,0,[])}catch(e){out[n.arguments[0].text]=null}}ts.forEachChild(n,w)})(sf);
return out;
}
