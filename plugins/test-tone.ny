;nyquist plug-in
;version 4
;type generate
;name "Test Tone"
;action "Generating tone..."
;author "AunuCore"
;control freq "Frequency" float "Hz" 440 20 20000
;control dur "Duration" float "seconds" 1.0 0.1 10

(osc freq dur)
