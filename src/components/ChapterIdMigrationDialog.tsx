import {
  Alert,
  Box,
  Button,
  CircularProgress,
  Dialog,
  DialogActions,
  DialogContent,
  DialogTitle,
  Divider,
  Typography,
} from '@mui/material'
import { useCallback, useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import type {
  AssetMigrationItem,
  AssetMigrationReport,
  MigrationItem,
  MigrationReport,
} from '../types'
import {
  formatInvokeError,
  migrateAssetIds,
  migrateChapterIds,
} from '../utils/commands'

interface ChapterIdMigrationDialogProps {
  open: boolean
  bookPath: string
  /** 编辑器还有未保存内容时为 false，避免迁移与自动保存互相干扰 */
  canApply: boolean
  onClose: () => void
  onApplied: (report: MigrationReport) => Promise<void> | void
}

function formatTime(ms: number, language: string): string {
  return new Date(ms).toLocaleString(language === 'zh' ? 'zh-CN' : 'en-US', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  })
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}

function MigrationRow({ item }: { item: MigrationItem }) {
  const { t, i18n } = useTranslation()
  const time = formatTime(item.used_time, i18n.language)
  return (
    <Box sx={{ px: 1.5, py: 1 }}>
      <Typography variant="body2" fontWeight={600} noWrap>
        {item.title || item.old_id}
      </Typography>
      <Typography
        variant="caption"
        color="text.secondary"
        sx={{ display: 'block', fontFamily: 'monospace', wordBreak: 'break-all' }}
      >
        {item.old_id} → {item.new_id}
      </Typography>
      <Typography
        variant="caption"
        color={item.fallback_time ? 'warning.main' : 'text.secondary'}
      >
        {t('migration.created', { time })}
        {item.fallback_time ? ` · ${t('migration.fallbackBadge')}` : ''}
      </Typography>
    </Box>
  )
}

function AssetMigrationRow({ item }: { item: AssetMigrationItem }) {
  const { t, i18n } = useTranslation()
  const time = formatTime(item.used_time, i18n.language)
  return (
    <Box sx={{ px: 1.5, py: 1 }}>
      <Typography
        variant="caption"
        color="text.secondary"
        sx={{ display: 'block', fontFamily: 'monospace', wordBreak: 'break-all' }}
      >
        {item.old_name} → {item.new_name}
      </Typography>
      <Typography
        variant="caption"
        color={item.fallback_time ? 'warning.main' : 'text.secondary'}
      >
        {formatSize(item.size)} · {t('migration.created', { time })}
        {item.fallback_time ? ` · ${t('migration.fallbackBadge')}` : ''}
      </Typography>
    </Box>
  )
}

function ItemList({ children }: { children: ReactNode }) {
  return (
    <Box
      sx={{
        mt: 1,
        maxHeight: '30vh',
        overflow: 'auto',
        border: 1,
        borderColor: 'divider',
        borderRadius: 1,
      }}
    >
      {children}
    </Box>
  )
}

export default function ChapterIdMigrationDialog({
  open,
  bookPath,
  canApply,
  onClose,
  onApplied,
}: ChapterIdMigrationDialogProps) {
  const { t } = useTranslation()
  const [chapterReport, setChapterReport] = useState<MigrationReport | null>(
    null,
  )
  const [assetReport, setAssetReport] = useState<AssetMigrationReport | null>(
    null,
  )
  const [loading, setLoading] = useState(false)
  const [applying, setApplying] = useState(false)
  const [appliedCount, setAppliedCount] = useState(0)
  const [error, setError] = useState<string | null>(null)

  const loadPlan = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [chapters, assets] = await Promise.all([
        migrateChapterIds(bookPath, true),
        migrateAssetIds(bookPath, true),
      ])
      setChapterReport(chapters)
      setAssetReport(assets)
    } catch (e) {
      setChapterReport(null)
      setAssetReport(null)
      setError(formatInvokeError(e))
    } finally {
      setLoading(false)
    }
  }, [bookPath])

  useEffect(() => {
    if (!open) return
    setAppliedCount(0)
    setApplying(false)
    void loadPlan()
  }, [open, loadPlan])

  const handleApply = useCallback(async () => {
    setApplying(true)
    setError(null)
    let chapterResult: MigrationReport | null = null
    try {
      chapterResult = await migrateChapterIds(bookPath, false)
      setChapterReport(chapterResult)
      const assetResult = await migrateAssetIds(bookPath, false)
      setAssetReport(assetResult)
      setAppliedCount(chapterResult.items.length + assetResult.items.length)
      await onApplied(chapterResult)
    } catch (e) {
      if (chapterResult) await onApplied(chapterResult)
      setError(formatInvokeError(e))
    } finally {
      setApplying(false)
    }
  }, [bookPath, onApplied])

  const chapterItems = chapterReport?.items ?? []
  const assetItems = assetReport?.items ?? []
  const hasItems = chapterItems.length > 0 || assetItems.length > 0
  const busy = loading || applying

  return (
    <Dialog open={open} onClose={busy ? undefined : onClose} maxWidth="sm" fullWidth>
      <DialogTitle>{t('migration.title')}</DialogTitle>
      <DialogContent dividers>
        <Typography variant="body2" color="text.secondary">
          {t('migration.intro')}
        </Typography>

        {loading ? (
          <Box sx={{ display: 'flex', justifyContent: 'center', py: 4 }}>
            <CircularProgress size={28} />
          </Box>
        ) : error ? (
          <Alert severity="error" sx={{ mt: 2 }}>
            {t('migration.error', { reason: error })}
          </Alert>
        ) : chapterReport && assetReport ? (
          <>
            <Alert
              severity={appliedCount > 0 ? 'success' : hasItems ? 'info' : 'success'}
              sx={{ mt: 2 }}
            >
              {appliedCount > 0
                ? t('migration.done', { n: appliedCount })
                : hasItems
                  ? t('migration.planSummary', {
                      n: chapterItems.length + assetItems.length,
                    })
                  : t('migration.empty')}
            </Alert>

            {chapterItems.length > 0 && (
              <>
                <Typography variant="subtitle2" sx={{ mt: 2 }}>
                  {t('migration.chaptersTitle', { n: chapterItems.length })}
                </Typography>
                <ItemList>
                  {chapterItems.map((item, index) => (
                    <Box key={item.old_id}>
                      {index > 0 && <Divider />}
                      <MigrationRow item={item} />
                    </Box>
                  ))}
                </ItemList>

                {chapterReport.skipped_v7 > 0 && (
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={{ display: 'block', mt: 1 }}
                  >
                    {t('migration.skippedV7', { n: chapterReport.skipped_v7 })}
                  </Typography>
                )}

                {chapterReport.fallback_ids.length > 0 && (
                  <Alert severity="warning" sx={{ mt: 2 }}>
                    <Typography variant="body2">
                      {t('migration.fallbackTitle')}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}
                    >
                      {chapterReport.fallback_ids.join(', ')}
                    </Typography>
                  </Alert>
                )}

                {chapterReport.skipped_missing_files.length > 0 && (
                  <Alert severity="warning" sx={{ mt: 2 }}>
                    <Typography variant="body2">
                      {t('migration.missingTitle')}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}
                    >
                      {chapterReport.skipped_missing_files.join(', ')}
                    </Typography>
                  </Alert>
                )}
              </>
            )}

            {assetItems.length > 0 && (
              <>
                <Typography variant="subtitle2" sx={{ mt: 2 }}>
                  {t('migration.attachmentsTitle', { n: assetItems.length })}
                </Typography>
                <ItemList>
                  {assetItems.map((item, index) => (
                    <Box key={item.old_name}>
                      {index > 0 && <Divider />}
                      <AssetMigrationRow item={item} />
                    </Box>
                  ))}
                </ItemList>

                <Typography
                  variant="caption"
                  color="text.secondary"
                  sx={{ display: 'block', mt: 1 }}
                >
                  {t('migration.assetUpdatedChapters', {
                    n: assetReport.updated_chapters,
                  })}
                  {assetReport.skipped_v7 > 0
                    ? ` · ${t('migration.assetSkippedV7', {
                        n: assetReport.skipped_v7,
                      })}`
                    : ''}
                </Typography>

                {assetReport.fallback_names.length > 0 && (
                  <Alert severity="warning" sx={{ mt: 2 }}>
                    <Typography variant="body2">
                      {t('migration.assetFallbackTitle')}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}
                    >
                      {assetReport.fallback_names.join(', ')}
                    </Typography>
                  </Alert>
                )}
              </>
            )}

            {!canApply && appliedCount === 0 && hasItems && (
              <Alert severity="info" sx={{ mt: 2 }}>
                {t('migration.applyBlocked')}
              </Alert>
            )}
          </>
        ) : null}
      </DialogContent>
      <DialogActions>
        <Button onClick={onClose} disabled={busy}>
          {t('common.close')}
        </Button>
        {appliedCount === 0 && (
          <Button onClick={() => void loadPlan()} disabled={busy}>
            {t('migration.retry')}
          </Button>
        )}
        <Button
          variant="contained"
          color="warning"
          onClick={() => void handleApply()}
          disabled={!hasItems || busy || !canApply || appliedCount > 0}
        >
          {applying ? t('migration.applying') : t('migration.apply')}
        </Button>
      </DialogActions>
    </Dialog>
  )
}
