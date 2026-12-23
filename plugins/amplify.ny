;nyquist plug-in
;version 4
;type process
;name "Amplify (Nyquist)"
;author "AunuCore"
;control gain "Gain" float "dB" 6 -24 24

(defun db-to-linear (db) (expt 10 (/ db 20)))
(scale (db-to-linear gain) *track*)
