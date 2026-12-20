module.exports=[270406,(e,t,r)=>{t.exports=e.x("next/dist/compiled/@opentelemetry/api",()=>require("next/dist/compiled/@opentelemetry/api"))},193695,(e,t,r)=>{t.exports=e.x("next/dist/shared/lib/no-fallback-error.external.js",()=>require("next/dist/shared/lib/no-fallback-error.external.js"))},814747,(e,t,r)=>{t.exports=e.x("path",()=>require("path"))},918622,(e,t,r)=>{t.exports=e.x("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js",()=>require("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js"))},556704,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/work-async-storage.external.js",()=>require("next/dist/server/app-render/work-async-storage.external.js"))},832319,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/work-unit-async-storage.external.js",()=>require("next/dist/server/app-render/work-unit-async-storage.external.js"))},324725,(e,t,r)=>{t.exports=e.x("next/dist/server/app-render/after-task-async-storage.external.js",()=>require("next/dist/server/app-render/after-task-async-storage.external.js"))},224361,(e,t,r)=>{t.exports=e.x("util",()=>require("util"))},254799,(e,t,r)=>{t.exports=e.x("crypto",()=>require("crypto"))},59639,(e,t,r)=>{t.exports=e.x("node:process",()=>require("node:process"))},500874,(e,t,r)=>{t.exports=e.x("buffer",()=>require("buffer"))},812057,(e,t,r)=>{t.exports=e.x("node:util",()=>require("node:util"))},793013,e=>{"use strict";async function t(e,r={}){let{apiId:a,apiSecret:s}=function(){let e=process.env.CREATIFY_API_KEY;if(!e)throw Error("CREATIFY_API_KEY environment variable not set");let[t,r]=e.includes(":")?e.split(":"):[e,e];return{apiId:t,apiSecret:r}}(),i=await fetch(`https://api.creatify.ai/api${e}`,{method:r.method??"GET",headers:{"X-API-ID":a,"X-API-KEY":s,"Content-Type":"application/json"},...r.body?{body:JSON.stringify(r.body)}:{}});if(!i.ok){let e=await i.text().catch(()=>"");throw Error(`Creatify API ${i.status}: ${e}`)}return i.json()}async function r(e){return t("/links",{method:"POST",body:{url:e}})}async function a(e){let r={link_id:e.linkId,aspect_ratio:e.aspectRatio??"16:9"};return e.voiceId&&(r.voice_id=e.voiceId),e.avatarId&&(r.avatar_id=e.avatarId),e.script&&(r.script=e.script),e.style&&(r.style=e.style),t("/link_to_videos",{method:"POST",body:r})}async function s(e){return t(`/link_to_videos/${e}`)}async function i(e,t=1e4,r=3e5){let a=Date.now();for(;Date.now()-a<r;){let r=await s(e);if("done"===r.status||"failed"===r.status)return r;await new Promise(e=>setTimeout(e,t))}return{id:e,status:"processing",error:`Video still processing after ${r/1e3}s`}}async function o(){return(await t("/workspace/remaining_credits")).remaining_credits??0}async function d(e){let t=await r(e.url);if(!t.id)return{id:"",status:"failed",error:"Failed to create link from URL"};let s=await a({linkId:t.id,aspectRatio:e.aspectRatio??"16:9",script:e.script,voiceId:e.voiceId,avatarId:e.avatarId});return s.id?!1!==e.waitForCompletion?i(s.id):s:{id:"",status:"failed",error:"Failed to create video"}}let n={problem_focused:`Stop copy-pasting from ChatGPT into spreadsheets.
CodeTether delivers real files automatically.
Trigger a task, walk away, get CSV, PDF, or code delivered by email.
Works with Zapier, n8n, Make.
Powered by MIT research.
Start free at CodeTether.io`,result_focused:`Get a 500-lead scoring spreadsheet delivered to your inbox.
Automatically.
CodeTether runs AI tasks in the background for 5 to 60 minutes.
Then delivers real files: CSV, PDF, code, reports.
No babysitting. No copy-pasting.
Works with Zapier, n8n, Make.
Start free at CodeTether.io`,comparison:`ChatGPT is a chat.
CodeTether is a worker.
ChatGPT gives you text. You copy, paste, format.
CodeTether delivers real files. CSV. PDF. Code. Reports.
Trigger once via Zapier. Walk away.
Get deliverables by email.
Powered by MIT research.
Start free at CodeTether.io`};async function c(e="problem_focused",t="16:9"){return d({url:"https://codetether.io",aspectRatio:t,script:n[e]})}e.s(["generateCodetetherVideoAd",()=>c,"generateVideoAd",()=>d,"getRemainingCredits",()=>o,"getVideo",()=>s])},240580,e=>{"use strict";var t=e.i(980350),r=e.i(341585);async function a(e){let a=(0,t.getCustomer)(e.customerId);e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID;let s=(await a.assets.create([{type:r.enums.AssetType.YOUTUBE_VIDEO,name:e.assetName??`YouTube Video ${e.youtubeVideoId}`,youtube_video_asset:{youtube_video_id:e.youtubeVideoId}}])).results[0].resource_name??"";return{assetId:s.split("/").pop()??"",resourceName:s}}async function s(e){let a=(0,t.getCustomer)(e.customerId),s=(await a.campaignBudgets.create([{name:`${e.name} Budget`,amount_micros:e.dailyBudgetMicros,delivery_method:r.enums.BudgetDeliveryMethod.STANDARD}])).results[0].resource_name,i={name:e.name,campaign_budget:s,advertising_channel_type:r.enums.AdvertisingChannelType.VIDEO,status:r.enums.CampaignStatus.PAUSED};switch(e.biddingStrategy??"MAXIMIZE_CONVERSIONS"){case"MAXIMIZE_CONVERSIONS":i.maximize_conversions={};break;case"TARGET_CPM":i.target_cpm={};break;case"TARGET_CPA":i.target_cpa={target_cpa_micros:e.targetCpaMicros??1e7}}return{campaignResourceName:(await a.campaigns.create([i])).results[0].resource_name,budgetResourceName:s}}async function i(e){let a=(0,t.getCustomer)(e.customerId),s=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,i="BUMPER"===e.type?r.enums.AdGroupType.VIDEO_BUMPER:r.enums.AdGroupType.VIDEO_TRUE_VIEW_IN_STREAM;return a.adGroups.create([{campaign:`customers/${s}/campaigns/${e.campaignId}`,name:e.name,status:r.enums.AdGroupStatus.ENABLED,type:i,cpm_bid_micros:e.cpmBidMicros}])}async function o(e){let s=(0,t.getCustomer)(e.customerId),i=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,{assetId:o}=await a({youtubeVideoId:e.youtubeVideoId,customerId:e.customerId}),d={action_button_label:e.callToAction??"Learn More"};return e.headline&&(d.action_headline=e.headline),s.adGroupAds.create([{ad_group:`customers/${i}/adGroups/${e.adGroupId}`,status:r.enums.AdGroupAdStatus.ENABLED,ad:{final_urls:[e.finalUrl],display_url:e.displayUrl,video_ad:{video:{asset:`customers/${i}/assets/${o}`},in_stream:d}}}])}async function d(e){let s=(0,t.getCustomer)(e.customerId),i=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,{assetId:o}=await a({youtubeVideoId:e.youtubeVideoId,customerId:e.customerId});return s.adGroupAds.create([{ad_group:`customers/${i}/adGroups/${e.adGroupId}`,status:r.enums.AdGroupAdStatus.ENABLED,ad:{final_urls:[e.finalUrl],display_url:e.displayUrl,video_ad:{video:{asset:`customers/${i}/assets/${o}`},bumper:{}}}}])}async function n(e){let r=(0,t.getCustomer)(e.customerId),a=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,s="ad_group_ad.ad.type IN ('VIDEO_TRUE_VIEW_IN_STREAM', 'VIDEO_BUMPER', 'VIDEO_RESPONSIVE')";return e.adGroupId&&(s+=` AND ad_group_ad.ad_group = 'customers/${a}/adGroups/${e.adGroupId}'`),e.campaignId&&(s+=` AND campaign.id = ${e.campaignId}`),r.query(`
        SELECT
            ad_group_ad.ad.id,
            ad_group_ad.ad.name,
            ad_group_ad.status,
            ad_group_ad.ad.type,
            ad_group_ad.ad_group,
            ad_group_ad.ad.final_urls,
            ad_group_ad.ad.display_url,
            ad_group_ad.ad.video_ad.video.asset,
            ad_group_ad.ad.video_ad.in_stream.action_button_label,
            ad_group_ad.ad.video_ad.in_stream.action_headline,
            metrics.impressions,
            metrics.clicks,
            metrics.cost_micros,
            metrics.conversions,
            metrics.video_views,
            metrics.video_view_rate
        FROM ad_group_ad
        WHERE ${s}
        ORDER BY ad_group_ad.ad.id
    `)}async function c(e){let r=(0,t.getCustomer)(e.customerId);return(await r.query(`
        SELECT
            campaign.id,
            campaign.name,
            campaign.status,
            metrics.impressions,
            metrics.clicks,
            metrics.cost_micros,
            metrics.conversions,
            metrics.video_views,
            metrics.video_view_rate,
            metrics.video_quartile_p25_rate,
            metrics.video_quartile_p50_rate,
            metrics.video_quartile_p75_rate,
            metrics.video_quartile_p100_rate,
            metrics.average_cpv,
            segments.date
        FROM campaign
        WHERE campaign.advertising_channel_type = 'VIDEO'
            AND segments.date BETWEEN '${e.startDate}' AND '${e.endDate}'
            AND campaign.status != 'REMOVED'
        ORDER BY metrics.cost_micros DESC
    `)).map(e=>({campaignId:String(e.campaign.id),campaignName:e.campaign.name,status:e.campaign.status,impressions:Number(e.metrics.impressions)||0,clicks:Number(e.metrics.clicks)||0,costMicros:Number(e.metrics.cost_micros)||0,conversions:Number(e.metrics.conversions)||0,videoViews:Number(e.metrics.video_views)||0,viewRate:Number(e.metrics.video_view_rate)||0,quartile25:Number(e.metrics.video_quartile_p25_rate)||0,quartile50:Number(e.metrics.video_quartile_p50_rate)||0,quartile75:Number(e.metrics.video_quartile_p75_rate)||0,quartile100:Number(e.metrics.video_quartile_p100_rate)||0,avgCpv:Number(e.metrics.average_cpv)||0,date:e.segments?.date}))}async function u(e){let r,a=e.finalUrl??"https://codetether.run",n=e.displayUrl??"codetether.run",c=await s({name:e.campaignName,dailyBudgetMicros:(0,t.dollarsToMicros)(e.dailyBudgetDollars),biddingStrategy:"MAXIMIZE_CONVERSIONS",customerId:e.customerId}),u=(c.campaignResourceName??"").split("/").pop(),p=((await i({campaignId:u,name:`${e.campaignName} - Video`,type:e.adType??"IN_STREAM",customerId:e.customerId})).results[0].resource_name??"").split("/").pop();return r="BUMPER"===e.adType?await d({adGroupId:p,youtubeVideoId:e.youtubeVideoId,finalUrl:a,displayUrl:n,customerId:e.customerId}):await o({adGroupId:p,youtubeVideoId:e.youtubeVideoId,finalUrl:a,displayUrl:n,headline:e.headline??"AI Agents That Actually Deliver",callToAction:e.callToAction??"Start Free",customerId:e.customerId}),{campaignResourceName:c.campaignResourceName,campaignId:u,budgetResourceName:c.budgetResourceName,adGroupId:p,adResourceName:r.results[0].resource_name,status:"PAUSED"}}e.s(["createBumperVideoAd",()=>d,"createInStreamVideoAd",()=>o,"createVideoAdGroup",()=>i,"createVideoCampaign",()=>s,"getVideoReport",()=>c,"launchVideoAdFromYouTube",()=>u,"listVideoAds",()=>n,"uploadYouTubeAsset",()=>a])},485685,e=>{e.v(e=>Promise.resolve().then(()=>e(254799)))},791961,e=>{e.v(e=>Promise.resolve().then(()=>e(312111)))},914210,e=>{e.v(t=>Promise.all(["server/chunks/[root-of-the-server]__d4412113._.js","server/chunks/[root-of-the-server]__a028253d._.js","server/chunks/b824c_node-fetch_src_index_5dd26296.js"].map(t=>e.l(t))).then(()=>t(662597)))},844027,e=>{e.v(t=>Promise.all(["server/chunks/[root-of-the-server]__bbc274bf._.js","server/chunks/[root-of-the-server]__a028253d._.js","server/chunks/b50d0_node-fetch_src_index_ace9281b.js"].map(t=>e.l(t))).then(()=>t(54860)))},281895,e=>{e.v(t=>Promise.all(["server/chunks/[root-of-the-server]__fa1a1744._.js","server/chunks/[root-of-the-server]__a028253d._.js","server/chunks/ef628_node-fetch_src_index_69670b48.js"].map(t=>e.l(t))).then(()=>t(833426)))}];

//# sourceMappingURL=%5Broot-of-the-server%5D__acdaf57b._.js.map