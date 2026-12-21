module.exports=[563037,a=>{"use strict";var b=a.i(718402),c=a.i(572131);function d(){let{data:a,status:d}=(0,b.useSession)(),e=(0,c.useRef)(!1),f,g=(0,c.useMemo)(()=>{let b="http://192.168.50.101:8001",c=a?.accessToken||void 0,d=function(a){if(!a)return{};let b=function(a){try{let b=a.split(".");if(b.length<2)return{};let c=b[1].replace(/-/g,"+").replace(/_/g,"/"),d=decodeURIComponent(atob(c).split("").map(a=>`%${`00${a.charCodeAt(0).toString(16)}`.slice(-2)}`).join(""));return JSON.parse(d)}catch{return{}}}(a);return{tenantId:b.tenant_id||b.tenantId||b["codetether:tenant_id"]||b.tid,tenantSlug:b.tenant_slug||b.tenantSlug||b["codetether:tenant_slug"]}}(c),e=a?.tenantId||a?.tenant_id||a?.user?.tenantId||a?.user?.tenant_id||f?.tenantId||f?.tenant_id||d.tenantId,g=a?.tenantSlug||a?.tenant_slug||a?.user?.tenantSlug||a?.user?.tenant_slug||f?.tenantSlug||f?.tenant_slug||d.tenantSlug;if(!a&&!c)return{apiUrl:b,tenantId:void 0,tenantSlug:void 0,hasDedicatedInstance:!1};let h=function(a,b){if(!a.startsWith("http://"))return a;try{let c=new URL(a);if(["localhost","127.0.0.1","[::1]"].includes(c.hostname)&&c.origin===b)return a}catch{}return a.replace(/^http:/,"https:")}(a?.tenantApiUrl||b,void 0),i=!!(g&&h.includes(g));return{apiUrl:h,tenantId:e,tenantSlug:g,hasDedicatedInstance:i}},[f?.tenantId,f?.tenantSlug,f?.tenant_id,f?.tenant_slug,a]);(0,c.useEffect)(()=>{e.current=!1},[a?.accessToken]);let h=(0,c.useCallback)(async(c,d={})=>{let f={"Content-Type":"application/json",...d.headers||{}},h=a?.accessToken||null;h&&(f.Authorization=`Bearer ${h}`),g.tenantId&&(f["X-Tenant-ID"]=g.tenantId);try{let a=c.startsWith("http")?c:`${g.apiUrl}${c}`,h=await fetch(a,{...d,headers:f,...void 0===d.credentials&&a.startsWith("/api/dev-backend")?{credentials:"omit"}:{}});if(401===h.status)return e.current||(e.current=!0,(0,b.signOut)({callbackUrl:"/login?error=session_expired"}).catch(()=>{})),{error:"Session expired. Please sign in again."};if(!h.ok){let a=await h.text();if(/^\s*<!doctype html/i.test(a)||/^\s*<html/i.test(a)||a.includes("<!DOCTYPE html>")){let a="/api"===g.apiUrl||g.apiUrl.endsWith("/api");if(404===h.status&&a)return{error:"API proxy route returned 404 HTML instead of JSON. Ensure Next.js rewrite is configured with A2A_API_BACKEND and restart `next dev`."};return{error:`Unexpected HTML response from API (HTTP ${h.status}). Check NEXT_PUBLIC_API_URL and Next.js rewrites.`}}let b=a;try{let c=JSON.parse(a);b=c?.detail||c?.message||a}catch{}if("string"==typeof b&&b.toLowerCase().includes("no tenant associated"))return{error:"No tenant is associated with this account yet. Complete tenant setup in registration/admin before using tenant-scoped features."};return{error:b||`HTTP ${h.status}`}}return{data:await h.json()}}catch(a){return{error:a instanceof Error?a.message:"Unknown error"}}},[a?.accessToken,g]);return{...g,tenantFetch:h,isLoading:"loading"===d,isAuthenticated:"authenticated"===d,hasTenant:!!g.tenantId}}function e(){let{data:a}=(0,b.useSession)();return(0,c.useMemo)(()=>{let b={"Content-Type":"application/json"};return a?.accessToken&&(b.Authorization=`Bearer ${a.accessToken}`),a?.tenantId&&(b["X-Tenant-ID"]=a.tenantId),b},[a])}a.s(["useTenantApi",()=>d,"useTenantHeaders",()=>e],563037)},551011,a=>{"use strict";var b=a.i(187924),c=a.i(572131),d=a.i(563037);function e(a){return(0,b.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...a,children:(0,b.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M5 13l4 4L19 7"})})}function f(a){return(0,b.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...a,children:(0,b.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"})})}function g(a){return(0,b.jsx)("svg",{viewBox:"0 0 24 24",fill:"currentColor",...a,children:(0,b.jsx)("path",{d:"M12 0c-6.626 0-12 5.373-12 12 0 5.302 3.438 9.8 8.207 11.387.599.111.793-.261.793-.577v-2.234c-3.338.726-4.033-1.416-4.033-1.416-.546-1.387-1.333-1.756-1.333-1.756-1.089-.745.083-.729.083-.729 1.205.084 1.839 1.237 1.839 1.237 1.07 1.834 2.807 1.304 3.492.997.107-.775.418-1.305.762-1.604-2.665-.305-5.467-1.334-5.467-5.931 0-1.311.469-2.381 1.236-3.221-.124-.303-.535-1.524.117-3.176 0 0 1.008-.322 3.301 1.23.957-.266 1.983-.399 3.003-.404 1.02.005 2.047.138 3.006.404 2.291-1.552 3.297-1.23 3.297-1.23.653 1.653.242 2.874.118 3.176.77.84 1.235 1.911 1.235 3.221 0 4.609-2.807 5.624-5.479 5.921.43.372.823 1.102.823 2.222v3.293c0 .319.192.694.801.576 4.765-1.589 8.199-6.086 8.199-11.386 0-6.627-5.373-12-12-12z"})})}function h(a){return(0,b.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...a,children:(0,b.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z"})})}function i(a){return(0,b.jsx)("svg",{fill:"none",viewBox:"0 0 24 24",stroke:"currentColor",...a,children:(0,b.jsx)("path",{strokeLinecap:"round",strokeLinejoin:"round",strokeWidth:2,d:"M13 10V3L4 14h7v7l9-11h-7z"})})}let j=[{step:1,title:"Get your API token",description:"Generate a CodeTether API token from Settings. You'll add this as a GitHub secret."},{step:2,title:"Add secret to repo",description:"Go to your repo → Settings → Secrets → New secret. Name it CODETETHER_TOKEN."},{step:3,title:"Add workflow file",description:"Copy the workflow below into .github/workflows/codetether-review.yml"},{step:4,title:"Open a PR",description:"Every new pull request will automatically get an AI-powered code review."}];function k(){var a;let k,{tenantFetch:l,isAuthenticated:m}=(0,d.useTenantApi)(),[n,o]=(0,c.useState)([]),[p,q]=(0,c.useState)(!0),[r,s]=(0,c.useState)("server"),[t,u]=(0,c.useState)(null),[v,w]=(0,c.useState)(""),x=(0,c.useCallback)(async()=>{if(!m)return void q(!1);try{let a=await l("/v1/agent/api-keys");o(a.data?.keys||[])}catch{}finally{q(!1)}},[m,l]);(0,c.useEffect)(()=>{x()},[x]);let y="full"===r?`# CodeTether — Full Integration (Review + Fix + Issue handling)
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
`:(k=(a=v||void 0)?`
          # extra_prompt: "${a}"`:"","local"===r?`# CodeTether Code Review — Self-Hosted (BYOK)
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
          model: "gpt-4o"${k}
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
          token: \${{ secrets.CODETETHER_TOKEN }}${k}
`);return(0,b.jsxs)("div",{className:"space-y-8 pb-12",children:[(0,b.jsxs)("div",{className:"flex items-center gap-4",children:[(0,b.jsx)("div",{className:"flex-shrink-0 w-12 h-12 bg-gray-900 dark:bg-white rounded-xl flex items-center justify-center",children:(0,b.jsx)(g,{className:"w-7 h-7 text-white dark:text-gray-900"})}),(0,b.jsxs)("div",{children:[(0,b.jsx)("h1",{className:"text-2xl font-bold text-gray-900 dark:text-white",children:"GitHub Actions"}),(0,b.jsx)("p",{className:"text-sm text-gray-500 dark:text-gray-400",children:"AI-powered code review on every pull request. 2-minute setup."})]})]}),(0,b.jsx)("div",{className:"grid grid-cols-1 md:grid-cols-3 gap-4",children:[{icon:i,title:"Auto Review",desc:"Every PR gets an instant AI review covering bugs, security, performance, and style."},{icon:h,title:"Auto Fix",desc:"Comment @codetether fix this on any PR line and the agent writes, commits, and pushes the fix."},{icon:g,title:"Bot Identity",desc:"Reviews post as the codetether[bot] — clean timeline, no personal account needed."}].map(({icon:a,title:c,desc:d})=>(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg p-5 border border-gray-200 dark:border-gray-700",children:[(0,b.jsx)(a,{className:"w-6 h-6 text-blue-500 mb-2"}),(0,b.jsx)("h3",{className:"font-semibold text-gray-900 dark:text-white text-sm",children:c}),(0,b.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-1",children:d})]},c))}),(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,b.jsx)("h2",{className:"text-lg font-semibold text-gray-900 dark:text-white mb-4",children:"Setup (2 minutes)"}),(0,b.jsx)("div",{className:"grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4",children:j.map(({step:a,title:c,description:d})=>(0,b.jsxs)("div",{className:"flex gap-3",children:[(0,b.jsx)("div",{className:"flex-shrink-0 w-8 h-8 rounded-full bg-blue-100 dark:bg-blue-900/30 text-blue-600 dark:text-blue-400 flex items-center justify-center text-sm font-bold",children:a}),(0,b.jsxs)("div",{children:[(0,b.jsx)("h3",{className:"font-medium text-gray-900 dark:text-white text-sm",children:c}),(0,b.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-0.5",children:d})]})]},a))})]}),(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,b.jsxs)("div",{className:"flex items-center justify-between",children:[(0,b.jsxs)("div",{className:"flex items-center gap-3",children:[(0,b.jsx)("span",{className:`inline-block h-2.5 w-2.5 rounded-full ${n.length>0?"bg-green-500":"bg-yellow-500"}`}),(0,b.jsxs)("h2",{className:"text-sm font-semibold text-gray-900 dark:text-white",children:["API Token",1!==n.length?"s":""]})]}),(0,b.jsx)("a",{href:"/dashboard/settings",className:"text-xs text-blue-600 dark:text-blue-400 hover:underline",children:n.length>0?"Manage tokens →":"Create token →"})]}),(0,b.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mt-2",children:n.length>0?`You have ${n.length} API key${1!==n.length?"s":""}. Add one as the CODETETHER_TOKEN secret in your GitHub repo.`:"Create an API token in Settings and add it as a GitHub repo secret named CODETETHER_TOKEN."})]}),(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,b.jsx)("h2",{className:"text-lg font-semibold text-gray-900 dark:text-white mb-4",children:"Choose your setup"}),(0,b.jsx)("div",{className:"grid grid-cols-1 md:grid-cols-3 gap-3",children:[{id:"server",label:"Cloud",badge:"Recommended",desc:"Fastest setup. Reviews run on CodeTether servers. No LLM keys needed."},{id:"local",label:"Self-Hosted (BYOK)",badge:"Private",desc:"Runs on your GitHub runner with your own OpenAI/Anthropic keys. No data leaves GitHub."},{id:"full",label:"Full Integration",badge:"Advanced",desc:"Review + fix comments + issue handling. Uses @codetether mentions for auto-fix."}].map(({id:a,label:c,badge:d,desc:e})=>(0,b.jsxs)("button",{onClick:()=>s(a),className:`text-left p-4 rounded-lg border-2 transition-colors ${r===a?"border-blue-500 bg-blue-50 dark:bg-blue-900/20":"border-gray-200 dark:border-gray-700 hover:border-gray-300 dark:hover:border-gray-600"}`,children:[(0,b.jsxs)("div",{className:"flex items-center gap-2 mb-1",children:[(0,b.jsx)("span",{className:"font-medium text-sm text-gray-900 dark:text-white",children:c}),(0,b.jsx)("span",{className:"text-[10px] px-1.5 py-0.5 rounded-full bg-blue-100 dark:bg-blue-900/30 text-blue-600 dark:text-blue-400 font-medium",children:d})]}),(0,b.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400",children:e})]},a))})]}),(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 overflow-hidden",children:[(0,b.jsxs)("div",{className:"flex items-center justify-between px-4 py-3 bg-gray-50 dark:bg-gray-700/50 border-b border-gray-200 dark:border-gray-700",children:[(0,b.jsxs)("div",{className:"flex items-center gap-2",children:[(0,b.jsxs)("div",{className:"flex gap-1.5",children:[(0,b.jsx)("div",{className:"w-3 h-3 rounded-full bg-red-400"}),(0,b.jsx)("div",{className:"w-3 h-3 rounded-full bg-yellow-400"}),(0,b.jsx)("div",{className:"w-3 h-3 rounded-full bg-green-400"})]}),(0,b.jsx)("span",{className:"text-xs text-gray-500 dark:text-gray-400 font-mono ml-2",children:".github/workflows/codetether-review.yml"})]}),(0,b.jsx)("button",{onClick:()=>{navigator.clipboard.writeText(y),u("workflow"),setTimeout(()=>u(null),2e3)},className:"flex items-center gap-1.5 text-xs text-gray-600 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white bg-white dark:bg-gray-600 px-3 py-1.5 rounded-md border border-gray-200 dark:border-gray-500 transition-colors",children:"workflow"===t?(0,b.jsxs)(b.Fragment,{children:[(0,b.jsx)(e,{className:"w-3.5 h-3.5 text-green-500"}),"Copied!"]}):(0,b.jsxs)(b.Fragment,{children:[(0,b.jsx)(f,{className:"w-3.5 h-3.5"}),"Copy"]})})]}),(0,b.jsx)("pre",{className:"p-4 text-xs text-gray-800 dark:text-gray-200 font-mono overflow-x-auto leading-relaxed",children:y})]}),"full"!==r&&(0,b.jsxs)("div",{className:"bg-white dark:bg-gray-800 rounded-lg border border-gray-200 dark:border-gray-700 p-6",children:[(0,b.jsx)("h2",{className:"text-sm font-semibold text-gray-900 dark:text-white mb-2",children:"Custom instructions (optional)"}),(0,b.jsx)("p",{className:"text-xs text-gray-500 dark:text-gray-400 mb-3",children:'Add extra instructions to focus the review. E.g. "Focus on security" or "Check for SQL injection".'}),(0,b.jsx)("input",{type:"text",value:v,onChange:a=>w(a.target.value),placeholder:"e.g. Focus on security issues and SQL injection",className:"w-full text-sm px-3 py-2 rounded-lg border border-gray-300 dark:border-gray-600 bg-white dark:bg-gray-700 text-gray-900 dark:text-white placeholder-gray-400 dark:placeholder-gray-500 focus:ring-2 focus:ring-blue-500 focus:border-transparent"})]}),(0,b.jsxs)("div",{className:"flex flex-wrap gap-4",children:[(0,b.jsxs)("a",{href:"https://github.com/rileyseaburg/codetether-agent",target:"_blank",rel:"noopener noreferrer",className:"flex items-center gap-2 px-4 py-2.5 bg-gray-900 dark:bg-white text-white dark:text-gray-900 rounded-lg text-sm font-medium hover:opacity-90 transition-opacity",children:[(0,b.jsx)(g,{className:"w-4 h-4"}),"View on GitHub"]}),(0,b.jsxs)("a",{href:"/dashboard/settings",className:"flex items-center gap-2 px-4 py-2.5 bg-white dark:bg-gray-800 text-gray-700 dark:text-gray-200 rounded-lg text-sm font-medium border border-gray-200 dark:border-gray-700 hover:bg-gray-50 dark:hover:bg-gray-700 transition-colors",children:[(0,b.jsx)(h,{className:"w-4 h-4"}),"Manage API Tokens"]})]})]})}a.s(["default",()=>k])}];

//# sourceMappingURL=src_d8fc2451._.js.map