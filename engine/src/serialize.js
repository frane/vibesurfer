// The page-side serializer, an expression yielding { ser, des }. The
// client libraries encode values the same way (testsurfer src/serialize.ts).
(function(){
function ser(v,seen){seen=seen||[];
if(v===undefined)return {$t:'u'};
if(typeof v==='number'){if(Number.isNaN(v))return {$t:'n',v:'NaN'};if(v===Infinity)return {$t:'n',v:'Infinity'};if(v===-Infinity)return {$t:'n',v:'-Infinity'};if(Object.is(v,-0))return {$t:'n',v:'-0'};return v;}
if(typeof v==='bigint')return {$t:'b',v:String(v)};
if(v===null||typeof v==='string'||typeof v==='boolean')return v;
if(typeof v==='function'||typeof v==='symbol')return {$t:'u'};
if(typeof Date==='function'&&v instanceof Date)return {$t:'d',v:v.toISOString()};
if(typeof RegExp==='function'&&v instanceof RegExp)return {$t:'r',v:[v.source,v.flags]};
if(typeof URL==='function'&&v instanceof URL)return {$t:'url',v:v.href};
if(typeof Error==='function'&&v instanceof Error)return {$t:'e',v:{name:v.name,message:v.message,stack:v.stack}};
if(typeof Node==='function'&&v instanceof Node)return {$t:'node',v:v.nodeName};
if(typeof Window==='function'&&v instanceof Window)return {$t:'win'};
if(seen.indexOf(v)>=0)return {$t:'cyc'};
seen.push(v);
try{
if(Array.isArray(v)||(typeof v.length==='number'&&typeof v!=='string'&&((typeof NodeList==='function'&&v instanceof NodeList)||(typeof HTMLCollection==='function'&&v instanceof HTMLCollection))))return Array.prototype.map.call(v,function(x){return ser(x,seen);});
if(typeof Map==='function'&&v instanceof Map)return {$t:'map',v:Array.from(v.entries()).map(function(e){return [ser(e[0],seen),ser(e[1],seen)];})};
if(typeof Set==='function'&&v instanceof Set)return {$t:'set',v:Array.from(v).map(function(x){return ser(x,seen);})};
if(ArrayBuffer.isView(v))return Array.from(v);
var o={};for(var k in v){try{o[k]=ser(v[k],seen);}catch(e){}}
return {$t:'o',v:o};
}finally{seen.pop();}}
var H={get:function(){return undefined;}};
function des(v){
if(v===null||typeof v!=='object')return v;
if(Array.isArray(v))return v.map(des);
switch(v.$t){
case 'u':return undefined;
case 'n':return v.v==='-0'?-0:Number(v.v);
case 'b':return BigInt(v.v);
case 'd':return new Date(v.v);
case 'r':return new RegExp(v.v[0],v.v[1]);
case 'url':return new URL(v.v);
case 'e':var e=new Error(v.v.message);e.name=v.v.name;return e;
case 'map':return new Map(v.v.map(function(p){return [des(p[0]),des(p[1])];}));
case 'set':return new Set(v.v.map(des));
case 'h':return H.get(v.v);
case 'o':var o={};for(var k in v.v)o[k]=des(v.v[k]);return o;
}
return v;}
return {ser:ser,des:des,H:H};})()
