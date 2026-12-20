module.exports=[918622,(e,t,r)=>{t.exports=e.x("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js",()=>require("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js"))},556704,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/work-async-storage.external.js",()=>require("next/dist/server/app-render/work-async-storage.external.js"))},832319,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/work-unit-async-storage.external.js",()=>require("next/dist/server/app-render/work-unit-async-storage.external.js"))},324725,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/after-task-async-storage.external.js",()=>require("next/dist/server/app-render/after-task-async-storage.external.js"))},270406,(e,t,r)=>{t.exports=e.x("next/dist/compiled/@opentelemetry/api",()=>require("next/dist/compiled/@opentelemetry/api"))},193695,(e,t,r)=>{t.exports=e.x("next/dist/shared/lib/no-fallback-error.external.js",()=>require("next/dist/shared/lib/no-fallback-error.external.js"))},686590,e=>{"use strict";var t=e.i(747909),r=e.i(174017),o=e.i(996250),a=e.i(759756),n=e.i(561916),i=e.i(174677),s=e.i(869741),d=e.i(316795),l=e.i(487718),p=e.i(995169),c=e.i(47587),u=e.i(666012),h=e.i(570101),m=e.i(626937),x=e.i(10372),g=e.i(193695);e.i(52474);var f=e.i(600220),b=e.i(89171);async function y(e){try{let t=await e.json();if(!t.name||!t.email)return b.NextResponse.json({error:"Name and email are required"},{status:400});let r=process.env.SENDGRID_API_KEY,o=process.env.CONTACT_NOTIFICATION_EMAIL||"riley@spotlessbinco.com",a=process.env.SENDGRID_FROM_EMAIL||"noreply@codetether.run";if(!r)return console.error("SENDGRID_API_KEY not configured"),b.NextResponse.json({error:"Email service not configured"},{status:500});let n=t.useCase?({coding:"AI Coding Assistants",support:"Customer Support Automation",data:"Data Pipeline Orchestration",research:"Research & Analysis",devops:"DevOps Automation",content:"Content Generation",other:"Other"})[t.useCase]||t.useCase:"Not specified",i=`
<!DOCTYPE html>
<html>
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
</head>
<body style="margin: 0; padding: 20px; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; background-color: #f3f4f6;">
  <div style="max-width: 600px; margin: 0 auto; background: white; border-radius: 8px; overflow: hidden; box-shadow: 0 1px 3px rgba(0,0,0,0.1);">
    <div style="background: linear-gradient(135deg, #0891b2 0%, #06b6d4 100%); padding: 24px; text-align: center;">
      <h1 style="margin: 0; color: white; font-size: 20px; font-weight: 600;">New Demo Request</h1>
    </div>
    <div style="padding: 24px;">
      <table style="width: 100%; border-collapse: collapse;">
        <tr>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb; font-weight: 600; color: #374151; width: 120px;">Name</td>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb;">${t.name}</td>
        </tr>
        <tr>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb; font-weight: 600; color: #374151;">Email</td>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb;">
            <a href="mailto:${t.email}" style="color: #0891b2;">${t.email}</a>
          </td>
        </tr>
        <tr>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb; font-weight: 600; color: #374151;">Company</td>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb;">${t.company||"Not provided"}</td>
        </tr>
        <tr>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb; font-weight: 600; color: #374151;">Use Case</td>
          <td style="padding: 12px; border-bottom: 1px solid #e5e7eb;">${n}</td>
        </tr>
        ${t.message?`
        <tr>
          <td style="padding: 12px; font-weight: 600; color: #374151; vertical-align: top;">Message</td>
          <td style="padding: 12px;">
            <div style="background: #f9fafb; padding: 12px; border-radius: 6px; white-space: pre-wrap;">${t.message}</div>
          </td>
        </tr>
        `:""}
      </table>
    </div>
    <div style="background: #f9fafb; padding: 16px; text-align: center; font-size: 12px; color: #6b7280;">
      Submitted via codetether.run contact form
    </div>
  </div>
</body>
</html>`,s=await fetch("https://api.sendgrid.com/v3/mail/send",{method:"POST",headers:{Authorization:`Bearer ${r}`,"Content-Type":"application/json"},body:JSON.stringify({personalizations:[{to:[{email:o}]}],from:{email:a,name:"CodeTether"},reply_to:{email:t.email,name:t.name},subject:`[CodeTether Demo] ${t.name} from ${t.company||"Unknown Company"}`,content:[{type:"text/html",value:i}]})});if(!s.ok){let e=await s.text();return console.error("SendGrid error:",s.status,e),b.NextResponse.json({error:"Failed to send notification"},{status:500})}let d=`
<!DOCTYPE html>
<html>
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
</head>
<body style="margin: 0; padding: 20px; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; background-color: #f3f4f6;">
  <div style="max-width: 600px; margin: 0 auto; background: white; border-radius: 8px; overflow: hidden; box-shadow: 0 1px 3px rgba(0,0,0,0.1);">
    <div style="background: linear-gradient(135deg, #0891b2 0%, #06b6d4 100%); padding: 24px; text-align: center;">
      <h1 style="margin: 0; color: white; font-size: 20px; font-weight: 600;">Thanks for reaching out!</h1>
    </div>
    <div style="padding: 24px;">
      <p style="margin: 0 0 16px; color: #374151; font-size: 16px;">
        Hi ${t.name},
      </p>
      <p style="margin: 0 0 16px; color: #374151; font-size: 16px;">
        Thanks for your interest in CodeTether! We've received your demo request and will be in touch within 24 hours.
      </p>
      <p style="margin: 0 0 16px; color: #374151; font-size: 16px;">
        In the meantime, feel free to:
      </p>
      <ul style="margin: 0 0 16px; padding-left: 24px; color: #374151;">
        <li style="margin-bottom: 8px;">Check out our <a href="https://docs.codetether.run" style="color: #0891b2;">documentation</a></li>
        <li style="margin-bottom: 8px;">Try the <a href="https://docs.codetether.run/getting-started/quickstart/" style="color: #0891b2;">quick start guide</a></li>
        <li style="margin-bottom: 8px;">Explore the <a href="https://github.com/rileyseaburg/codetether" style="color: #0891b2;">GitHub repository</a></li>
      </ul>
      <p style="margin: 0; color: #374151; font-size: 16px;">
        Best,<br>
        The CodeTether Team
      </p>
    </div>
    <div style="background: #f9fafb; padding: 16px; text-align: center; font-size: 12px; color: #6b7280;">
      <a href="https://codetether.run" style="color: #0891b2;">codetether.run</a> |
      <a href="https://docs.codetether.run" style="color: #0891b2;">docs</a> |
      <a href="https://github.com/rileyseaburg/codetether" style="color: #0891b2;">github</a>
    </div>
  </div>
</body>
</html>`;return await fetch("https://api.sendgrid.com/v3/mail/send",{method:"POST",headers:{Authorization:`Bearer ${r}`,"Content-Type":"application/json"},body:JSON.stringify({personalizations:[{to:[{email:t.email}]}],from:{email:a,name:"CodeTether"},subject:"Thanks for contacting CodeTether!",content:[{type:"text/html",value:d}]})}),console.log("Contact form submitted:",{name:t.name,email:t.email,company:t.company,useCase:t.useCase}),b.NextResponse.json({success:!0})}catch(e){return console.error("Contact form error:",e),b.NextResponse.json({error:"Internal server error"},{status:500})}}e.s(["POST",()=>y],266122);var v=e.i(266122);let w=new t.AppRouteRouteModule({definition:{kind:r.RouteKind.APP_ROUTE,page:"/api/contact/route",pathname:"/api/contact",filename:"route",bundlePath:""},distDir:".next",relativeProjectDir:"",resolvedPagePath:"[project]/src/app/api/contact/route.ts",nextConfigOutput:"standalone",userland:v}),{workAsyncStorage:R,workUnitAsyncStorage:C,serverHooks:E}=w;function T(){return(0,o.patchFetch)({workAsyncStorage:R,workUnitAsyncStorage:C})}async function A(e,t,o){w.isDev&&(0,a.addRequestMeta)(e,"devRequestTimingInternalsEnd",process.hrtime.bigint());let b="/api/contact/route";b=b.replace(/\/index$/,"")||"/";let y=await w.prepare(e,t,{srcPage:b,multiZoneDraftMode:!1});if(!y)return t.statusCode=400,t.end("Bad Request"),null==o.waitUntil||o.waitUntil.call(o,Promise.resolve()),null;let{buildId:v,params:R,nextConfig:C,parsedUrl:E,isDraftMode:T,prerenderManifest:A,routerServerContext:N,isOnDemandRevalidate:k,revalidateOnlyGenerated:O,resolvedPathname:S,clientReferenceManifest:P,serverActionsManifest:I}=y,_=(0,s.normalizeAppPath)(b),j=!!(A.dynamicRoutes[_]||A.routes[S]),q=async()=>((null==N?void 0:N.render404)?await N.render404(e,t,E,!1):t.end("This page could not be found"),null);if(j&&!T){let e=!!A.routes[S],t=A.dynamicRoutes[_];if(t&&!1===t.fallback&&!e){if(C.experimental.adapterPath)return await q();throw new g.NoFallbackError}}let D=null;!j||w.isDev||T||(D="/index"===(D=S)?"/":D);let $=!0===w.isDev||!j,U=j&&!$;I&&P&&(0,i.setManifestsSingleton)({page:b,clientReferenceManifest:P,serverActionsManifest:I});let H=e.method||"GET",M=(0,n.getTracer)(),z=M.getActiveScopeSpan(),F={params:R,prerenderManifest:A,renderOpts:{experimental:{authInterrupts:!!C.experimental.authInterrupts},cacheComponents:!!C.cacheComponents,supportsDynamicResponse:$,incrementalCache:(0,a.getRequestMeta)(e,"incrementalCache"),cacheLifeProfiles:C.cacheLife,waitUntil:o.waitUntil,onClose:e=>{t.on("close",e)},onAfterTaskError:void 0,onInstrumentationRequestError:(t,r,o,a)=>w.onRequestError(e,t,o,a,N)},sharedContext:{buildId:v}},B=new d.NodeNextRequest(e),K=new d.NodeNextResponse(t),G=l.NextRequestAdapter.fromNodeNextRequest(B,(0,l.signalFromNodeResponse)(t));try{let i=async e=>w.handle(G,F).finally(()=>{if(!e)return;e.setAttributes({"http.status_code":t.statusCode,"next.rsc":!1});let r=M.getRootSpanAttributes();if(!r)return;if(r.get("next.span_type")!==p.BaseServerSpan.handleRequest)return void console.warn(`Unexpected root span type '${r.get("next.span_type")}'. Please report this Next.js issue https://github.com/vercel/next.js`);let o=r.get("next.route");if(o){let t=`${H} ${o}`;e.setAttributes({"next.route":o,"http.route":o,"next.span_name":t}),e.updateName(t)}else e.updateName(`${H} ${b}`)}),s=!!(0,a.getRequestMeta)(e,"minimalMode"),d=async a=>{var n,d;let l=async({previousCacheEntry:r})=>{try{if(!s&&k&&O&&!r)return t.statusCode=404,t.setHeader("x-nextjs-cache","REVALIDATED"),t.end("This page could not be found"),null;let n=await i(a);e.fetchMetrics=F.renderOpts.fetchMetrics;let d=F.renderOpts.pendingWaitUntil;d&&o.waitUntil&&(o.waitUntil(d),d=void 0);let l=F.renderOpts.collectedTags;if(!j)return await (0,u.sendResponse)(B,K,n,F.renderOpts.pendingWaitUntil),null;{let e=await n.blob(),t=(0,h.toNodeOutgoingHttpHeaders)(n.headers);l&&(t[x.NEXT_CACHE_TAGS_HEADER]=l),!t["content-type"]&&e.type&&(t["content-type"]=e.type);let r=void 0!==F.renderOpts.collectedRevalidate&&!(F.renderOpts.collectedRevalidate>=x.INFINITE_CACHE)&&F.renderOpts.collectedRevalidate,o=void 0===F.renderOpts.collectedExpire||F.renderOpts.collectedExpire>=x.INFINITE_CACHE?void 0:F.renderOpts.collectedExpire;return{value:{kind:f.CachedRouteKind.APP_ROUTE,status:n.status,body:Buffer.from(await e.arrayBuffer()),headers:t},cacheControl:{revalidate:r,expire:o}}}}catch(t){throw(null==r?void 0:r.isStale)&&await w.onRequestError(e,t,{routerKind:"App Router",routePath:b,routeType:"route",revalidateReason:(0,c.getRevalidateReason)({isStaticGeneration:U,isOnDemandRevalidate:k})},!1,N),t}},p=await w.handleResponse({req:e,nextConfig:C,cacheKey:D,routeKind:r.RouteKind.APP_ROUTE,isFallback:!1,prerenderManifest:A,isRoutePPREnabled:!1,isOnDemandRevalidate:k,revalidateOnlyGenerated:O,responseGenerator:l,waitUntil:o.waitUntil,isMinimalMode:s});if(!j)return null;if((null==p||null==(n=p.value)?void 0:n.kind)!==f.CachedRouteKind.APP_ROUTE)throw Object.defineProperty(Error(`Invariant: app-route received invalid cache entry ${null==p||null==(d=p.value)?void 0:d.kind}`),"__NEXT_ERROR_CODE",{value:"E701",enumerable:!1,configurable:!0});s||t.setHeader("x-nextjs-cache",k?"REVALIDATED":p.isMiss?"MISS":p.isStale?"STALE":"HIT"),T&&t.setHeader("Cache-Control","private, no-cache, no-store, max-age=0, must-revalidate");let g=(0,h.fromNodeOutgoingHttpHeaders)(p.value.headers);return s&&j||g.delete(x.NEXT_CACHE_TAGS_HEADER),!p.cacheControl||t.getHeader("Cache-Control")||g.get("Cache-Control")||g.set("Cache-Control",(0,m.getCacheControlHeader)(p.cacheControl)),await (0,u.sendResponse)(B,K,new Response(p.value.body,{headers:g,status:p.value.status||200})),null};z?await d(z):await M.withPropagatedContext(e.headers,()=>M.trace(p.BaseServerSpan.handleRequest,{spanName:`${H} ${b}`,kind:n.SpanKind.SERVER,attributes:{"http.method":H,"http.target":e.url}},d))}catch(t){if(t instanceof g.NoFallbackError||await w.onRequestError(e,t,{routerKind:"App Router",routePath:_,routeType:"route",revalidateReason:(0,c.getRevalidateReason)({isStaticGeneration:U,isOnDemandRevalidate:k})},!1,N),j)throw t;return await (0,u.sendResponse)(B,K,new Response(null,{status:500})),null}}e.s(["handler",()=>A,"patchFetch",()=>T,"routeModule",()=>w,"serverHooks",()=>E,"workAsyncStorage",()=>R,"workUnitAsyncStorage",()=>C],686590)}];

//# sourceMappingURL=%5Broot-of-the-server%5D__ab0b0151._.js.map