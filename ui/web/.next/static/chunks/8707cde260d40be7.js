(globalThis.TURBOPACK||(globalThis.TURBOPACK=[])).push(["object"==typeof document?document.currentScript:void 0,374522,e=>{"use strict";e.i(247167);var t=e.i(526732),r=e.i(271645);function s(){let{data:e,status:s}=(0,t.useSession)(),a=(0,r.useRef)(!1),n=(()=>{try{let e=localStorage.getItem("a2a_user");return e?JSON.parse(e):void 0}catch{return}})(),o=(0,r.useMemo)(()=>{let t="http://192.168.50.101:8001",r=e?.accessToken,s=localStorage.getItem("a2a_token")||localStorage.getItem("access_token")||void 0,a=r||s,o=function(e){if(!e)return{};let t=function(e){try{let t=e.split(".");if(t.length<2)return{};let r=t[1].replace(/-/g,"+").replace(/_/g,"/"),s=decodeURIComponent(atob(r).split("").map(e=>`%${`00${e.charCodeAt(0).toString(16)}`.slice(-2)}`).join(""));return JSON.parse(s)}catch{return{}}}(e);return{tenantId:t.tenant_id||t.tenantId||t["codetether:tenant_id"]||t.tid,tenantSlug:t.tenant_slug||t.tenantSlug||t["codetether:tenant_slug"]}}(a),i=e?.tenantId||e?.tenant_id||e?.user?.tenantId||e?.user?.tenant_id||n?.tenantId||n?.tenant_id||o.tenantId,l=e?.tenantSlug||e?.tenant_slug||e?.user?.tenantSlug||e?.user?.tenant_slug||n?.tenantSlug||n?.tenant_slug||o.tenantSlug;if(!e&&!a)return{apiUrl:t,tenantId:void 0,tenantSlug:void 0,hasDedicatedInstance:!1};let d=function(e,t){if(!e.startsWith("http://"))return e;try{let r=new URL(e);if(["localhost","127.0.0.1","[::1]"].includes(r.hostname)&&r.origin===t)return e}catch{}return e.replace(/^http:/,"https:")}(e?.tenantApiUrl||t,window.location.origin),c=!!(l&&d.includes(l));return{apiUrl:d,tenantId:i,tenantSlug:l,hasDedicatedInstance:c}},[n?.tenantId,n?.tenantSlug,n?.tenant_id,n?.tenant_slug,e]);(0,r.useEffect)(()=>{a.current=!1},[e?.accessToken]);let i=(0,r.useCallback)(async(r,s={})=>{let n={"Content-Type":"application/json",...s.headers||{}},i=e?.accessToken,l=localStorage.getItem("a2a_token")||localStorage.getItem("access_token"),d=i||l;d&&(n.Authorization=`Bearer ${d}`),o.tenantId&&(n["X-Tenant-ID"]=o.tenantId);try{let e=r.startsWith("http")?r:`${o.apiUrl}${r}`,i=await fetch(e,{...s,headers:n,...void 0===s.credentials&&e.startsWith("/api/dev-backend")?{credentials:"omit"}:{}});if(401===i.status)return a.current||(a.current=!0,localStorage.removeItem("a2a_token"),localStorage.removeItem("access_token"),localStorage.removeItem("a2a_refresh_token"),localStorage.removeItem("a2a_session"),localStorage.removeItem("a2a_user"),document.cookie="a2a_token=; path=/; max-age=0",(0,t.signOut)({callbackUrl:"/login?error=session_expired"}).catch(()=>{})),{error:"Session expired. Please sign in again."};if(!i.ok){let e=await i.text();if(/^\s*<!doctype html/i.test(e)||/^\s*<html/i.test(e)||e.includes("<!DOCTYPE html>")){let e="/api"===o.apiUrl||o.apiUrl.endsWith("/api");if(404===i.status&&e)return{error:"API proxy route returned 404 HTML instead of JSON. Ensure Next.js rewrite is configured with A2A_API_BACKEND and restart `next dev`."};return{error:`Unexpected HTML response from API (HTTP ${i.status}). Check NEXT_PUBLIC_API_URL and Next.js rewrites.`}}let t=e;try{let r=JSON.parse(e);t=r?.detail||r?.message||e}catch{}if("string"==typeof t&&t.toLowerCase().includes("no tenant associated"))return{error:"No tenant is associated with this account yet. Complete tenant setup in registration/admin before using tenant-scoped features."};return{error:t||`HTTP ${i.status}`}}return{data:await i.json()}}catch(e){return{error:e instanceof Error?e.message:"Unknown error"}}},[e?.accessToken,o]);return{...o,tenantFetch:i,isLoading:"loading"===s,isAuthenticated:"authenticated"===s||!!(localStorage.getItem("a2a_token")||localStorage.getItem("access_token")),hasTenant:!!o.tenantId}}function a(){let{data:e}=(0,t.useSession)();return(0,r.useMemo)(()=>{let t={"Content-Type":"application/json"};return e?.accessToken&&(t.Authorization=`Bearer ${e.accessToken}`),e?.tenantId&&(t["X-Tenant-ID"]=e.tenantId),t},[e])}e.s(["useTenantApi",()=>s,"useTenantHeaders",()=>a],374522)},367184,e=>{"use strict";var t=e.i(843476),r=e.i(271645),s=e.i(374522);function a(e){return(0,t.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...e,children:(0,t.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M5 13l4 4L19 7"})})}function n(e){return(0,t.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...e,children:(0,t.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"})})}function o(e){return(0,t.jsx)("svg",{viewBox:"0 0 24 24",fill:"currentColor",...e,children:(0,t.jsx)("path",{d:"M12 0c-6.626 0-12 5.373-12 12 0 5.302 3.438 9.8 8.207 11.387.599.111.793-.261.793-.577v-2.234c-3.338.726-4.033-1.416-4.033-1.416-.546-1.387-1.333-1.756-1.333-1.756-1.089-.745.083-.729.083-.729 1.205.084 1.839 1.237 1.839 1.237 1.07 1.834 2.807 1.304 3.492.997.107-.775.418-1.305.762-1.604-2.665-.305-5.467-1.334-5.467-5.931 0-1.311.469-2.381 1.236-3.221-.124-.303-.535-1.524.117-3.176 0 0 1.008-.322 3.301 1.23.957-.266 1.983-.399 3.003-.404 1.02.005 2.047.138 3.006.404 2.291-1.552 3.297-1.23 3.297-1.23.653 1.653.242 2.874.118 3.176.77.84 1.235 1.911 1.235 3.221 0 4.609-2.807 5.624-5.479 5.921.43.372.823 1.102.823 2.222v3.293c0 .319.192.694.801.576 4.765-1.589 8.199-6.086 8.199-11.386 0-6.627-5.373-12-12-12z"})})}function i(e){return(0,t.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...e,children:(0,t.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z"})})}function l(e){return(0,t.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...e,children:(0,t.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M13 10V3L4 14h7v7l9-11h-7z"})})}let d=[{step:1,title:"Get your API token",description:"Generate a CodeTether API token from Settings. You'll add this as a GitHub secret."},{step:2,title:"Add secret to repo",description:"Go to your repo → Settings → Secrets → New secret. Name it CODETETHER_TOKEN."},{step:3,title:"Add workflow file",description:"Copy the workflow below into .github/workflows/codetether-review.yml"},{step:4,title:"Open a PR",description:"Every new pull request will automatically get an AI-powered code review."}];function c(){var e;let c,{tenantFetch:u,isAuthenticated:g}=(0,s.useTenantApi)(),[h,m]=(0,r.useState)([]),[p,x]=(0,r.useState)(!0),[b,y]=(0,r.useState)("server"),[w,k]=(0,r.useState)(null),[v,f]=(0,r.useState)(""),j=((window.location.protocol,window.location.host.replace(/^app\./,"api.")),(0,r.useCallback)(async()=>{if(!g)return void x(!1);try{let e=await u("/v1/agent/api-keys");m(e.data?.keys||[])}catch{}finally{x(!1)}},[g,u]));(0,r.useEffect)(()=>{j()},[j]);let N="full"===b?`# CodeTether — Full Integration (Review + Fix + Issue handling)
#
# This workflow handles:
#   - PR reviews on every pull request
#   - @codetether fix requests via comments
#   - Issue handling when assigned or labeled
#
# Setup:
#   1. Create a CodeTether API token (Settings → API Tokens)
#   2. Add CODETETHER_TOKEN as a repo secret
#   3. (Optional) Create a GitHub App for bot identity comments
#   4. Copy this file to .github/workflows/codetether-review.yml

name: CodeTether Review

on:
  pull_request:
    types: [opened, synchronize, reopened]
  issues:
    types: [assigned, labeled]
  issue_comment:
    types: [created]
  pull_request_review_comment:
    types: [created]

concurrency:
  group: codetether-review-\${{ github.event_name }}-\${{ github.event.pull_request.number || github.event.issue.number }}
  cancel-in-progress: true

permissions:
  contents: write
  pull-requests: write
  issues: write

jobs:
  review:
    runs-on: ubuntu-latest
    timeout-minutes: 25
    if: >
      github.event_name == 'pull_request' ||
      (github.event_name == 'issues' && (
        github.event.action == 'assigned' ||
        contains(github.event.issue.labels.*.name, 'codetether')
      )) ||
      (github.event_name == 'issue_comment' && contains(github.event.comment.body, '@codetether')) ||
      (github.event_name == 'pull_request_review_comment' && contains(github.event.comment.body, '@codetether'))
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0

      - name: CodeTether Review
        uses: rileyseaburg/codetether-agent@main
        with:
          token: \${{ secrets.CODETETHER_TOKEN }}
          max_steps: "60"
          task_wait_seconds: "1200"
`:(c=(e=v||void 0)?`
          # extra_prompt: "${e}"`:"","local"===b?`# CodeTether Code Review — Self-Hosted (BYOK)
#
# Runs the agent in your GitHub Actions runner with your own LLM keys.
# No data leaves your infrastructure.
#
# Setup:
#   1. Add OPENAI_API_KEY (or ANTHROPIC_API_KEY) as a repo secret
#   2. Add CODETETHER_TOKEN as a repo secret
#   3. Copy this file to .github/workflows/codetether-review.yml

name: CodeTether Review

on:
  pull_request:
    types: [opened, synchronize, reopened]

concurrency:
  group: codetether-review-\${{ github.event.pull_request.number }}
  cancel-in-progress: true

permissions:
  contents: read
  pull-requests: write

jobs:
  review:
    runs-on: ubuntu-latest
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0

      - name: CodeTether Review (BYOK)
        uses: rileyseaburg/codetether-agent@main
        with:
          token: \${{ secrets.CODETETHER_TOKEN }}
          mode: "local"
          api_key: \${{ secrets.OPENAI_API_KEY }}
          model: "gpt-4o"${c}
`:`# CodeTether Code Review
#
# AI-powered code review on every pull request.
# Setup takes 2 minutes — no LLM keys needed.
#
# Setup:
#   1. Sign up at https://codetether.run
#   2. Go to Settings → API Tokens → Create Token
#   3. Add token as repo secret: CODETETHER_TOKEN
#   4. Copy this file to .github/workflows/codetether-review.yml
#   5. Done — every PR gets an AI review.

name: CodeTether Review

on:
  pull_request:
    types: [opened, synchronize, reopened]

concurrency:
  group: codetether-review-\${{ github.event.pull_request.number }}
  cancel-in-progress: true

permissions:
  contents: read
  pull-requests: write

jobs:
  review:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0

      - name: CodeTether Review
        uses: rileyseaburg/codetether-agent@main
        with:
          token: \${{ secrets.CODETETHER_TOKEN }}${c}
`);return(0,t.jsxs)("div",{className:"space-y-8 pb-12",children:[(0,t.jsxs)("div",{className:"flex items-center gap-4",children:[(0,t.jsx)("div",{className:"flex-shrink-0 w-12 h-12 bg-gray-900 dark:bg-white rounded-xl flex items-center justify-center",children:(0,t.jsx)(o,{className:"w-7 h-7 text-white dark:text-gray-900"})}),(0,t.jsxs)("div",{children:[(0,t.jsx)("h1",{className:"text-2xl font-bold text-gray-900 dark:text-white",children:"GitHub Actions"}),(0,t.jsx)("p",{className:"text-sm text-gray-500 dark:text-gray-400",children:"AI-powered code review on every pull request. 2-minute setup."})]})]}),(0,t.jsx)("div",{className:"grid grid-cols-1 md:grid-cols-3 gap-4",children:[{icon:l,title:"Auto Review",desc:"Every PR gets an instant AI review covering bugs, security, performance, and style."},{icon:i,title:"Auto Fix",desc:"Comment @codetether fix this on any PR line and the agent writes, commits, and pushes the fix."},{icon:o,title:"Bot Identity",desc:"Reviews post as the codetether[bot] — clean timeline, no personal account needed."}].map(({icon:e,title:r,desc:s})=>(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg p-5 border border-gray-200 dark:border-gray-700",children:[(0,t.jsx)(e,{className:"w-6 h-6 text-blue-500 mb-2"}),(0,t.jsx)("h3",{className:"font-semibold text-gray-900 dark:text-white text-sm",children:r}),(0,t.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-1",children:s})]},r))}),(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,t.jsx)("h2",{className:"text-lg font-semibold text-gray-900 dark:text-white mb-4",children:"Setup (2 minutes)"}),(0,t.jsx)("div",{className:"grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4",children:d.map(({step:e,title:r,description:s})=>(0,t.jsxs)("div",{className:"flex gap-3",children:[(0,t.jsx)("div",{className:"flex-shrink-0 w-8 h-8 rounded-full bg-blue-100 dark:bg-blue-900/30 text-blue-600 dark:text-blue-400 flex items-center justify-center text-sm font-bold",children:e}),(0,t.jsxs)("div",{children:[(0,t.jsx)("h3",{className:"font-medium text-gray-900 dark:text-white text-sm",children:r}),(0,t.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-0.5",children:s})]})]},e))})]}),(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,t.jsxs)("div",{className:"flex items-center justify-between",children:[(0,t.jsxs)("div",{className:"flex items-center gap-3",children:[(0,t.jsx)("span",{className:`inline-block h-2.5 w-2.5 rounded-full ${h.length>0?"bg-green-500":"bg-yellow-500"}`}),(0,t.jsxs)("h2",{className:"text-sm font-semibold text-gray-900 dark:text-white",children:["API Token",1!==h.length?"s":""]})]}),(0,t.jsx)("a",{href:"/dashboard/settings",className:"text-xs text-blue-600 dark:text-blue-400 hover:underline",children:h.length>0?"Manage tokens →":"Create token →"})]}),(0,t.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-2",children:h.length>0?`You have ${h.length} API key${1!==h.length?"s":""}. Add one as the CODETETHER_TOKEN secret in your GitHub repo.`:"Create an API token in Settings and add it as a GitHub repo secret named CODETETHER_TOKEN."})]}),(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,t.jsx)("h2",{className:"text-lg font-semibold text-gray-900 dark:text-white mb-4",children:"Choose your setup"}),(0,t.jsx)("div",{className:"grid grid-cols-1 md:grid-cols-3 gap-3",children:[{id:"server",label:"Cloud",badge:"Recommended",desc:"Fastest setup. Reviews run on CodeTether servers. No LLM keys needed."},{id:"local",label:"Self-Hosted (BYOK)",badge:"Private",desc:"Runs on your GitHub runner with your own OpenAI/Anthropic keys. No data leaves GitHub."},{id:"full",label:"Full Integration",badge:"Advanced",desc:"Review + fix comments + issue handling. Uses @codetether mentions for auto-fix."}].map(({id:e,label:r,badge:s,desc:a})=>(0,t.jsxs)("button",{onClick:()=>y(e),className:`text-left p-4 rounded-lg border-2 transition-colors ${b===e?"border-blue-500 bg-blue-50 dark:bg-blue-900/20":"border-gray-200 dark:border-gray-700 hover:border-gray-300 dark:hover:border-gray-600"}`,children:[(0,t.jsxs)("div",{className:"flex items-center gap-2 mb-1",children:[(0,t.jsx)("span",{className:"font-medium text-sm text-gray-900 dark:text-white",children:r}),(0,t.jsx)("span",{className:"text-[10px] px-1.5 py-0.5 rounded-full bg-blue-100 dark:bg-blue-900/30 text-blue-600 dark:text-blue-400 font-medium",children:s})]}),(0,t.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400",children:a})]},e))})]}),(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 overflow-hidden",children:[(0,t.jsxs)("div",{className:"flex items-center justify-between px-4 py-3 bg-gray-50 dark:bg-gray-700/50 border-b border-gray-200 dark:border-gray-700",children:[(0,t.jsxs)("div",{className:"flex items-center gap-2",children:[(0,t.jsxs)("div",{className:"flex gap-1.5",children:[(0,t.jsx)("div",{className:"w-3 h-3 rounded-full bg-red-400"}),(0,t.jsx)("div",{className:"w-3 h-3 rounded-full bg-yellow-400"}),(0,t.jsx)("div",{className:"w-3 h-3 rounded-full bg-green-400"})]}),(0,t.jsx)("span",{className:"text-xs text-gray-500 dark:text-gray-400 font-mono ml-2",children:".github/workflows/codetether-review.yml"})]}),(0,t.jsx)("button",{onClick:()=>{navigator.clipboard.writeText(N),k("workflow"),setTimeout(()=>k(null),2e3)},className:"flex items-center gap-1.5 text-xs text-gray-600 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white bg-white dark:bg-gray-600 px-3 py-1.5 rounded-md border border-gray-200 dark:border-gray-500 transition-colors",children:"workflow"===w?(0,t.jsxs)(t.Fragment,{children:[(0,t.jsx)(a,{className:"w-3.5 h-3.5 text-green-500"}),"Copied!"]}):(0,t.jsxs)(t.Fragment,{children:[(0,t.jsx)(n,{className:"w-3.5 h-3.5"}),"Copy"]})})]}),(0,t.jsx)("pre",{className:"p-4 text-xs text-gray-800 dark:text-gray-200 font-mono overflow-x-auto leading-relaxed",children:N})]}),"full"!==b&&(0,t.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,t.jsx)("h2",{className:"text-sm font-semibold text-gray-900 dark:text-white mb-2",children:"Custom instructions (optional)"}),(0,t.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mb-3",children:'Add extra instructions to focus the review. E.g. "Focus on security" or "Check for SQL injection".'}),(0,t.jsx)("input",{type:"text",value:v,onChange:e=>f(e.target.value),placeholder:"e.g. Focus on security issues and SQL injection",className:"w-full text-sm px-3 py-2 rounded-lg border border-gray-300 dark:border-gray-600 bg-white dark:bg-gray-700 text-gray-900 dark:text-white placeholder-gray-400 dark:placeholder-gray-500 focus:ring-2 focus:ring-blue-500 focus:border-transparent"})]}),(0,t.jsxs)("div",{className:"flex flex-wrap gap-4",children:[(0,t.jsxs)("a",{href:"https://github.com/rileyseaburg/codetether-agent",target:"_blank",rel:"noopener noreferrer",className:"flex items-center gap-2 px-4 py-2.5 bg-gray-900 dark:bg-white text-white dark:text-gray-900 rounded-lg text-sm font-medium hover:opacity-90 transition-opacity",children:[(0,t.jsx)(o,{className:"w-4 h-4"}),"View on GitHub"]}),(0,t.jsxs)("a",{href:"/dashboard/settings",className:"flex items-center gap-2 px-4 py-2.5 bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-200 rounded-lg text-sm font-medium border border-gray-200 dark:border-gray-700 hover:bg-gray-50 dark:hover:bg-gray-700 transition-colors",children:[(0,t.jsx)(i,{className:"w-4 h-4"}),"Manage API Tokens"]})]})]})}e.s(["default",()=>c])}]);