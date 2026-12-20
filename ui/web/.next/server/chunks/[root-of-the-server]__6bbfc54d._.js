module.exports=[270406,(e,r,t)=>{r.exports=e.x("next/dist/compiled/@opentelemetry/api",()=>require("next/dist/compiled/@opentelemetry/api"))},193695,(e,r,t)=>{r.exports=e.x("next/dist/shared/lib/no-fallback-error.external.js",()=>require("next/dist/shared/lib/no-fallback-error.external.js"))},814747,(e,r,t)=>{r.exports=e.x("path",()=>require("path"))},918622,(e,r,t)=>{r.exports=e.x("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js",()=>require("next/dist/compiled/next-server/app-page-turbo.runtime.prod.js"))},556704,(e,r,t)=>{r.exports=e.x("next/dist/server/app-render/work-async-storage.external.js",()=>require("next/dist/server/app-render/work-async-storage.external.js"))},832319,(e,r,t)=>{r.exports=e.x("next/dist/server/app-render/work-unit-async-storage.external.js",()=>require("next/dist/server/app-render/work-unit-async-storage.external.js"))},324725,(e,r,t)=>{r.exports=e.x("next/dist/server/app-render/after-task-async-storage.external.js",()=>require("next/dist/server/app-render/after-task-async-storage.external.js"))},224361,(e,r,t)=>{r.exports=e.x("util",()=>require("util"))},254799,(e,r,t)=>{r.exports=e.x("crypto",()=>require("crypto"))},59639,(e,r,t)=>{r.exports=e.x("node:process",()=>require("node:process"))},500874,(e,r,t)=>{r.exports=e.x("buffer",()=>require("buffer"))},812057,(e,r,t)=>{r.exports=e.x("node:util",()=>require("node:util"))},240580,e=>{"use strict";var r=e.i(980350),t=e.i(341585);async function a(e){let a=(0,r.getCustomer)(e.customerId);e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID;let s=(await a.assets.create([{type:t.enums.AssetType.YOUTUBE_VIDEO,name:e.assetName??`YouTube Video ${e.youtubeVideoId}`,youtube_video_asset:{youtube_video_id:e.youtubeVideoId}}])).results[0].resource_name??"";return{assetId:s.split("/").pop()??"",resourceName:s}}async function s(e){let a=(0,r.getCustomer)(e.customerId),s=(await a.campaignBudgets.create([{name:`${e.name} Budget`,amount_micros:e.dailyBudgetMicros,delivery_method:t.enums.BudgetDeliveryMethod.STANDARD}])).results[0].resource_name,i={name:e.name,campaign_budget:s,advertising_channel_type:t.enums.AdvertisingChannelType.VIDEO,status:t.enums.CampaignStatus.PAUSED};switch(e.biddingStrategy??"MAXIMIZE_CONVERSIONS"){case"MAXIMIZE_CONVERSIONS":i.maximize_conversions={};break;case"TARGET_CPM":i.target_cpm={};break;case"TARGET_CPA":i.target_cpa={target_cpa_micros:e.targetCpaMicros??1e7}}return{campaignResourceName:(await a.campaigns.create([i])).results[0].resource_name,budgetResourceName:s}}async function i(e){let a=(0,r.getCustomer)(e.customerId),s=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,i="BUMPER"===e.type?t.enums.AdGroupType.VIDEO_BUMPER:t.enums.AdGroupType.VIDEO_TRUE_VIEW_IN_STREAM;return a.adGroups.create([{campaign:`customers/${s}/campaigns/${e.campaignId}`,name:e.name,status:t.enums.AdGroupStatus.ENABLED,type:i,cpm_bid_micros:e.cpmBidMicros}])}async function o(e){let s=(0,r.getCustomer)(e.customerId),i=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,{assetId:o}=await a({youtubeVideoId:e.youtubeVideoId,customerId:e.customerId}),d={action_button_label:e.callToAction??"Learn More"};return e.headline&&(d.action_headline=e.headline),s.adGroupAds.create([{ad_group:`customers/${i}/adGroups/${e.adGroupId}`,status:t.enums.AdGroupAdStatus.ENABLED,ad:{final_urls:[e.finalUrl],display_url:e.displayUrl,video_ad:{video:{asset:`customers/${i}/assets/${o}`},in_stream:d}}}])}async function d(e){let s=(0,r.getCustomer)(e.customerId),i=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,{assetId:o}=await a({youtubeVideoId:e.youtubeVideoId,customerId:e.customerId});return s.adGroupAds.create([{ad_group:`customers/${i}/adGroups/${e.adGroupId}`,status:t.enums.AdGroupAdStatus.ENABLED,ad:{final_urls:[e.finalUrl],display_url:e.displayUrl,video_ad:{video:{asset:`customers/${i}/assets/${o}`},bumper:{}}}}])}async function u(e){let t=(0,r.getCustomer)(e.customerId),a=e.customerId??process.env.GOOGLE_ADS_CUSTOMER_ID,s="ad_group_ad.ad.type IN ('VIDEO_TRUE_VIEW_IN_STREAM', 'VIDEO_BUMPER', 'VIDEO_RESPONSIVE')";return e.adGroupId&&(s+=` AND ad_group_ad.ad_group = 'customers/${a}/adGroups/${e.adGroupId}'`),e.campaignId&&(s+=` AND campaign.id = ${e.campaignId}`),t.query(`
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
    `)}async function c(e){let t=(0,r.getCustomer)(e.customerId);return(await t.query(`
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
    `)).map(e=>({campaignId:String(e.campaign.id),campaignName:e.campaign.name,status:e.campaign.status,impressions:Number(e.metrics.impressions)||0,clicks:Number(e.metrics.clicks)||0,costMicros:Number(e.metrics.cost_micros)||0,conversions:Number(e.metrics.conversions)||0,videoViews:Number(e.metrics.video_views)||0,viewRate:Number(e.metrics.video_view_rate)||0,quartile25:Number(e.metrics.video_quartile_p25_rate)||0,quartile50:Number(e.metrics.video_quartile_p50_rate)||0,quartile75:Number(e.metrics.video_quartile_p75_rate)||0,quartile100:Number(e.metrics.video_quartile_p100_rate)||0,avgCpv:Number(e.metrics.average_cpv)||0,date:e.segments?.date}))}async function n(e){let t,a=e.finalUrl??"https://codetether.run",u=e.displayUrl??"codetether.run",c=await s({name:e.campaignName,dailyBudgetMicros:(0,r.dollarsToMicros)(e.dailyBudgetDollars),biddingStrategy:"MAXIMIZE_CONVERSIONS",customerId:e.customerId}),n=(c.campaignResourceName??"").split("/").pop(),m=((await i({campaignId:n,name:`${e.campaignName} - Video`,type:e.adType??"IN_STREAM",customerId:e.customerId})).results[0].resource_name??"").split("/").pop();return t="BUMPER"===e.adType?await d({adGroupId:m,youtubeVideoId:e.youtubeVideoId,finalUrl:a,displayUrl:u,customerId:e.customerId}):await o({adGroupId:m,youtubeVideoId:e.youtubeVideoId,finalUrl:a,displayUrl:u,headline:e.headline??"AI Agents That Actually Deliver",callToAction:e.callToAction??"Start Free",customerId:e.customerId}),{campaignResourceName:c.campaignResourceName,campaignId:n,budgetResourceName:c.budgetResourceName,adGroupId:m,adResourceName:t.results[0].resource_name,status:"PAUSED"}}e.s(["createBumperVideoAd",()=>d,"createInStreamVideoAd",()=>o,"createVideoAdGroup",()=>i,"createVideoCampaign",()=>s,"getVideoReport",()=>c,"launchVideoAdFromYouTube",()=>n,"listVideoAds",()=>u,"uploadYouTubeAsset",()=>a])},485685,e=>{e.v(e=>Promise.resolve().then(()=>e(254799)))},791961,e=>{e.v(e=>Promise.resolve().then(()=>e(312111)))},914210,e=>{e.v(r=>Promise.all(["server/chunks/[root-of-the-server]__23957ce5._.js","server/chunks/[root-of-the-server]__a028253d._.js","server/chunks/b824c_node-fetch_src_index_5dd26296.js"].map(r=>e.l(r))).then(()=>r(662597)))}];

//# sourceMappingURL=%5Broot-of-the-server%5D__6bbfc54d._.js.map