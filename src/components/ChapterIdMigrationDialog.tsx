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
import { useTranslation } from 'react-i18next'

import type { MigrationItem, MigrationReport } from '../types'
import { formatInvokeError, migrateChapterIds } from '../utils/commands'

interface ChapterIdMigrationDialogProps {
  open: boolean
  bookPath: string
  /** 编辑器还有未保存内容时为 false，避免迁移与自动保存互相干扰 */
  canApply: boolean
  onClose: () => void
  onApplied: (report: MigrationReport) => Promise<void> | void
}

function MigrationRow({ item }: { item: MigrationItem }) {
  const { t, i18n } = useTranslation()
  const time = new Date(item.used_time).toLocaleString(
    i18n.language === 'zh' ? 'zh-CN' : 'en-US',
    {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
    },
  )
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

export default function ChapterIdMigrationDialog({
  open,
  bookPath,
  canApply,
  onClose,
  onApplied,
}: ChapterIdMigrationDialogProps) {
  const { t } = useTranslation()
  const [report, setReport] = useState<MigrationReport | null>(null)
  const [loading, setLoading] = useState(false)
  const [applying, setApplying] = useState(false)
  const [appliedCount, setAppliedCount] = useState(0)
  const [error, setError] = useState<string | null>(null)

  const loadPlan = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      setReport(await migrateChapterIds(bookPath, true))
    } catch (e) {
      setReport(null)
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
    try {
      const result = await migrateChapterIds(bookPath, false)
      setReport(result)
      setAppliedCount(result.items.length)
      await onApplied(result)
    } catch (e) {
      setError(formatInvokeError(e))
    } finally {
      setApplying(false)
    }
  }, [bookPath, onApplied])

  const items = report?.items ?? []
  const hasItems = items.length > 0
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
        ) : report ? (
          <>
            <Alert
              severity={appliedCount > 0 ? 'success' : hasItems ? 'info' : 'success'}
              sx={{ mt: 2 }}
            >
              {appliedCount > 0
                ? t('migration.done', { n: appliedCount })
                : hasItems
                  ? t('migration.planSummary', { n: items.length })
                  : t('migration.empty')}
            </Alert>

            {hasItems && (
              <>
                <Box
                  sx={{
                    mt: 2,
                    maxHeight: '42vh',
                    overflow: 'auto',
                    border: 1,
                    borderColor: 'divider',
                    borderRadius: 1,
                  }}
                >
                  {items.map((item, index) => (
                    <Box key={item.old_id}>
                      {index > 0 && <Divider />}
                      <MigrationRow item={item} />
                    </Box>
                  ))}
                </Box>

                {report.skipped_v7 > 0 && (
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={{ display: 'block', mt: 1 }}
                  >
                    {t('migration.skippedV7', { n: report.skipped_v7 })}
                  </Typography>
                )}

                {report.fallback_ids.length > 0 && (
                  <Alert severity="warning" sx={{ mt: 2 }}>
                    <Typography variant="body2">
                      {t('migration.fallbackTitle')}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}
                    >
                      {report.fallback_ids.join(', ')}
                    </Typography>
                  </Alert>
                )}

                {report.skipped_missing_files.length > 0 && (
                  <Alert severity="warning" sx={{ mt: 2 }}>
                    <Typography variant="body2">
                      {t('migration.missingTitle')}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ fontFamily: 'monospace', wordBreak: 'break-all' }}
                    >
                      {report.skipped_missing_files.join(', ')}
                    </Typography>
                  </Alert>
                )}

                {!canApply && appliedCount === 0 && (
                  <Alert severity="info" sx={{ mt: 2 }}>
                    {t('migration.applyBlocked')}
                  </Alert>
                )}
              </>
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
