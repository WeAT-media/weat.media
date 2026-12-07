import { isDeepStrictEqual } from 'node:util'
import { ARTICLE_COLLECTION } from '../paidContent.js'
import { loadConfig } from '../config.js'
import { cooldownRepo } from '../cooldown.js'
import { createDb, identityRepo } from '../db.js'
import { createPdsClient, type PdsSession } from '../pds.js'
import { createSecretBox } from '../secretbox.js'
import { standardDocument, standardPublication, STANDARD_DOC_COLLECTION, STANDARD_PUBLICATION_COLLECTION, STANDARD_PUBLICATION_RKEY } from '../standardDoc.js'

const config = loadConfig()
const dryRun = process.argv.includes('--dry-run')
const sql = createDb(config.DATABASE_URL)
const pds = createPdsClient(config.PDS_URL, config.PDS_ADMIN_PASSWORD)
const secrets = createSecretBox(config.SECRETS_KEY)
const cooldown = cooldownRepo(sql)
const identities = identityRepo(sql)
const sessions = new Map<string, Promise<PdsSession>>()
const passwords = new Map<string, Promise<string | undefined>>()
const publications = new Set<string>()
const skipped = new Set<string>()
const failed = new Set<string>()
let publicationsUpdated = 0
let publicationsCurrent = 0
let updated = 0
let current = 0
let ineligible = 0

function password(did: string) {
  let pending = passwords.get(did)
  if (!pending) {
    pending = cooldown.getCreds(did).then(async (creds) => {
      if (creds) return secrets.open(creds.enc)
      const linked = await identities.listByDid(did)
      return linked[0] ? secrets.open(linked[0].pdsPasswordEnc) : undefined
    })
    passwords.set(did, pending)
  }
  return pending
}

function session(did: string, secret: string) {
  let pending = sessions.get(did)
  if (!pending) {
    pending = pds.createSession(did, secret)
    sessions.set(did, pending)
  }
  return pending
}

async function ensurePublication(did: string, handle: string, secret: string) {
  if (publications.has(did)) return
  const record = standardPublication(config.PUBLIC_URL, handle)
  const existing = await pds.getRecord(did, STANDARD_PUBLICATION_COLLECTION, STANDARD_PUBLICATION_RKEY)
  if (existing && isDeepStrictEqual(existing, record)) publicationsCurrent++
  else {
    if (!dryRun) {
      const s = await session(did, secret)
      await pds.putRecord(s.accessJwt, did, STANDARD_PUBLICATION_COLLECTION, STANDARD_PUBLICATION_RKEY, record)
    }
    publicationsUpdated++
  }
  publications.add(did)
}

async function updateArticle(did: string, handle: string, rkey: string, article: Record<string, unknown>) {
  if ((article.source as { crawledAt?: unknown } | undefined)?.crawledAt) {
    ineligible++
    return
  }
  const doc = standardDocument(article, did, rkey)
  if (!doc) {
    ineligible++
    return
  }
  const secret = await password(did)
  if (!secret) {
    skipped.add(did)
    return
  }
  await ensurePublication(did, handle, secret)
  const existing = await pds.getRecord(did, STANDARD_DOC_COLLECTION, rkey)
  if (existing && isDeepStrictEqual(existing, doc)) {
    current++
    return
  }
  if (!dryRun) {
    const s = await session(did, secret)
    await pds.putRecord(s.accessJwt, did, STANDARD_DOC_COLLECTION, rkey, doc)
  }
  updated++
}

async function updateRepo(did: string) {
  const { handle } = await pds.describeRepo(did)
  let cursor: string | undefined
  do {
    const page = await pds.listRecords(did, ARTICLE_COLLECTION, 100, cursor)
    for (const row of page.records) {
      const rkey = row.uri.split('/').pop()
      if (!rkey) continue
      try {
        await updateArticle(did, handle, rkey, row.value)
      } catch (error) {
        failed.add(`${row.uri}: ${error instanceof Error ? error.message : String(error)}`)
      }
    }
    cursor = page.cursor
  } while (cursor)
}

try {
  console.log(dryRun ? 'Режим dry-run: записи не изменяются' : 'Обновление standard.site')
  let cursor: string | undefined
  do {
    const page = await pds.listRepos(1000, cursor)
    for (const repo of page.repos) {
      if (repo.active !== false) await updateRepo(repo.did)
    }
    cursor = page.cursor
  } while (cursor)
  console.log(JSON.stringify({ dryRun, publicationsUpdated, publicationsCurrent, updated, current, ineligible, skippedAuthors: skipped.size, failed: failed.size }, null, 2))
  for (const did of skipped) console.log(`Пропущен автор без app-password: ${did}`)
  for (const error of failed) console.error(`Ошибка: ${error}`)
  if (failed.size) process.exitCode = 1
} finally {
  await sql.end()
}
